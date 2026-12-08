//! Live Istio mesh summary for the Istio overview tab.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::{Context, Subscription, Window};
use k8s_openapi::api::apps::v1::{DaemonSet, Deployment};
use k8s_openapi::api::core::v1::{Namespace, Pod};
use kube::ResourceExt;
use tokio::sync::watch;

use crate::cluster::ClusterState;
use crate::models::resources::catalog::IstioKind;
use crate::models::resources::istio::{self, IstioMeshStats, IstioTrafficGraph, MeshResourceCount};
use crate::models::{NamespaceScope, ResourceFilter, ResourceKind, SnapshotPhase};
use crate::repository;
use crate::repository::prometheus;
use crate::repository::store::StoreSnapshot;

const GRAPH_REFRESH: Duration = Duration::from_secs(5);

pub struct IstioOverviewViewModel {
    active: Arc<AtomicBool>,
    epoch: u64,
    pods: Option<Arc<StoreSnapshot>>,
    namespaces: Option<Arc<StoreSnapshot>>,
    deployments: Option<Arc<StoreSnapshot>>,
    daemonsets: Option<Arc<StoreSnapshot>>,
    resources: BTreeMap<IstioKind, Arc<StoreSnapshot>>,
    stats: IstioMeshStats,
    error: Option<String>,
    subscriptions: Vec<repository::Subscription>,
    pump_cancel: Option<watch::Sender<()>>,
    #[allow(dead_code)] // held for its Drop side-effect: unsubscribes the cluster observer
    cluster_sub: Subscription,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum SourceKind {
    Pods,
    Namespaces,
    Deployments,
    DaemonSets,
    Istio(IstioKind),
}

impl SourceKind {
    fn resource_kind(self) -> ResourceKind {
        match self {
            Self::Pods => ResourceKind::Pods,
            Self::Namespaces => ResourceKind::Namespaces,
            Self::Deployments => ResourceKind::Deployments,
            Self::DaemonSets => ResourceKind::DaemonSets,
            Self::Istio(kind) => ResourceKind::Istio(kind),
        }
    }
}

impl IstioOverviewViewModel {
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let epoch = cx.global::<ClusterState>().context_epoch();
        let cluster_sub = cx.observe_global::<ClusterState>(|this, cx| {
            let epoch = cx.global::<ClusterState>().context_epoch();
            if epoch == this.epoch {
                return;
            }
            this.epoch = epoch;
            if !this.is_active() {
                this.cancel_pump();
                return;
            }
            this.subscribe(cx);
        });
        let mut this = Self {
            active: Arc::new(AtomicBool::new(true)),
            epoch,
            pods: None,
            namespaces: None,
            deployments: None,
            daemonsets: None,
            resources: BTreeMap::new(),
            stats: IstioMeshStats::default(),
            error: None,
            subscriptions: Vec::new(),
            pump_cancel: None,
            cluster_sub,
        };
        this.subscribe(cx);
        this
    }

    pub fn stats(&self) -> &IstioMeshStats {
        &self.stats
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        let was_active = self.active.swap(active, Ordering::Relaxed);
        if was_active == active {
            return;
        }
        if active {
            self.subscribe(cx);
        } else {
            self.cancel_pump();
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.subscriptions.is_empty() {
            self.subscribe(cx);
            return;
        }
        for subscription in &self.subscriptions {
            subscription.refresh();
        }
        cx.notify();
    }

    fn subscribe(&mut self, cx: &mut Context<Self>) {
        self.cancel_pump();
        self.subscriptions.clear();
        self.resources.clear();
        self.error = None;

        let (cancel, cancel_rx) = watch::channel(());
        self.pump_cancel = Some(cancel);

        for source in [
            SourceKind::Pods,
            SourceKind::Namespaces,
            SourceKind::Deployments,
            SourceKind::DaemonSets,
        ] {
            self.subscribe_source(cx, source, cancel_rx.clone());
        }
        for kind in IstioKind::ALL {
            self.subscribe_source(cx, SourceKind::Istio(kind), cancel_rx.clone());
        }
        self.recompute();
        cx.notify();
    }

    fn subscribe_source(
        &mut self,
        cx: &mut Context<Self>,
        source: SourceKind,
        mut cancel_rx: watch::Receiver<()>,
    ) {
        let kind = source.resource_kind();
        let subscription =
            match repository::subscribe(cx, kind, NamespaceScope::All, ResourceFilter::default()) {
                Ok(subscription) => subscription,
                Err(error) => {
                    if self.error.is_none() {
                        self.error = Some(error);
                    }
                    return;
                }
            };
        let Some(mut receiver) = crate::repository::store::existing_store_snapshot(cx, kind) else {
            return;
        };
        subscription.set_paused(!self.is_active());
        if matches!(receiver.borrow().phase(), SnapshotPhase::Error(_)) {
            subscription.refresh();
        }
        self.set_source(source, receiver.borrow().clone());
        self.subscriptions.push(subscription);

        cx.spawn(async move |this, cx| {
            loop {
                tokio::select! {
                    _ = cancel_rx.changed() => break,
                    changed = receiver.changed() => {
                        if changed.is_err() {
                            break;
                        }
                    }
                }
                let snapshot = receiver.borrow_and_update().clone();
                let applied = this.update(cx, |this, cx| {
                    this.set_source(source, snapshot);
                    cx.notify();
                });
                if applied.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn set_source(&mut self, source: SourceKind, snapshot: Arc<StoreSnapshot>) {
        if !matches!(source, SourceKind::Istio(_))
            && let SnapshotPhase::Error(message) = snapshot.phase()
            && self.error.is_none()
        {
            self.error = Some(message.clone());
        }
        match source {
            SourceKind::Pods => self.pods = Some(snapshot),
            SourceKind::Namespaces => self.namespaces = Some(snapshot),
            SourceKind::Deployments => self.deployments = Some(snapshot),
            SourceKind::DaemonSets => self.daemonsets = Some(snapshot),
            SourceKind::Istio(kind) => {
                self.resources.insert(kind, snapshot);
            }
        }
        self.recompute();
    }

    fn recompute(&mut self) {
        let namespaces = typed_objects::<Namespace>(self.namespaces.as_ref());
        let pods = typed_objects::<Pod>(self.pods.as_ref());
        let deployments = typed_objects::<Deployment>(self.deployments.as_ref());
        let daemonsets = typed_objects::<DaemonSet>(self.daemonsets.as_ref());
        let resources = IstioKind::ALL
            .iter()
            .copied()
            .map(|kind| self.resource_count(kind))
            .collect();
        self.stats = istio::summarize(
            namespaces.iter().copied(),
            pods.iter().copied(),
            deployments.iter().copied(),
            daemonsets.iter().copied(),
            resources,
        );
    }

    fn resource_count(&self, kind: IstioKind) -> MeshResourceCount {
        let snapshot = self.resources.get(&kind);
        let count = snapshot
            .map(|snapshot| snapshot.objects().len())
            .unwrap_or(0);
        let invalid = snapshot
            .map(|snapshot| {
                snapshot
                    .objects()
                    .iter()
                    .filter(|record| record.summary.status == "error")
                    .count()
            })
            .unwrap_or(0);
        let phase = snapshot
            .map(|snapshot| snapshot.phase().clone())
            .unwrap_or(SnapshotPhase::Loading);
        MeshResourceCount {
            kind,
            count,
            invalid,
            phase,
        }
    }

    fn cancel_pump(&mut self) {
        if let Some(cancel) = self.pump_cancel.take() {
            let _ = cancel.send(());
        }
        self.subscriptions.clear();
    }
}

impl Drop for IstioOverviewViewModel {
    fn drop(&mut self) {
        self.cancel_pump();
    }
}

pub struct IstioTrafficViewModel {
    active: Arc<AtomicBool>,
    epoch: u64,
    modes: BTreeMap<String, &'static str>,
    graph: IstioTrafficGraph,
    loading: bool,
    error: Option<String>,
    namespaces: Option<repository::Subscription>,
    namespace_cancel: Option<watch::Sender<()>>,
    graph_cancel: Option<watch::Sender<bool>>,
    #[allow(dead_code)] // held for its Drop side-effect: unsubscribes the cluster observer
    cluster_sub: Subscription,
}

impl IstioTrafficViewModel {
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let epoch = cx.global::<ClusterState>().context_epoch();
        let cluster_sub = cx.observe_global::<ClusterState>(|this, cx| {
            let epoch = cx.global::<ClusterState>().context_epoch();
            if epoch == this.epoch {
                return;
            }
            this.epoch = epoch;
            if !this.is_active() {
                this.cancel();
                return;
            }
            this.subscribe(cx);
        });
        let mut this = Self {
            active: Arc::new(AtomicBool::new(true)),
            epoch,
            modes: BTreeMap::new(),
            graph: IstioTrafficGraph::default(),
            loading: false,
            error: None,
            namespaces: None,
            namespace_cancel: None,
            graph_cancel: None,
            cluster_sub,
        };
        this.subscribe(cx);
        this
    }

    pub fn graph(&self) -> &IstioTrafficGraph {
        &self.graph
    }

    pub fn modes(&self) -> &BTreeMap<String, &'static str> {
        &self.modes
    }

    pub fn loading(&self) -> bool {
        self.loading
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        let was_active = self.active.swap(active, Ordering::Relaxed);
        if was_active == active {
            return;
        }
        if active {
            self.subscribe(cx);
        } else {
            self.cancel();
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if let Some(namespaces) = &self.namespaces {
            namespaces.refresh();
        } else {
            self.subscribe(cx);
            return;
        }
        self.subscribe_graph(cx);
        cx.notify();
    }

    fn subscribe(&mut self, cx: &mut Context<Self>) {
        self.cancel();
        let subscription = match repository::subscribe(
            cx,
            ResourceKind::Namespaces,
            NamespaceScope::All,
            ResourceFilter::default(),
        ) {
            Ok(subscription) => subscription,
            Err(error) => {
                self.error = Some(error);
                self.loading = false;
                return;
            }
        };
        let Some(mut receiver) =
            crate::repository::store::existing_store_snapshot(cx, ResourceKind::Namespaces)
        else {
            return;
        };
        self.modes = namespace_modes(&receiver.borrow());
        self.namespaces = Some(subscription);
        let (cancel, mut cancel_rx) = watch::channel(());
        self.namespace_cancel = Some(cancel);

        cx.spawn(async move |this, cx| {
            loop {
                tokio::select! {
                    _ = cancel_rx.changed() => break,
                    changed = receiver.changed() => {
                        if changed.is_err() {
                            break;
                        }
                    }
                }
                let snapshot = receiver.borrow_and_update().clone();
                if this
                    .update(cx, |this, cx| {
                        this.modes = namespace_modes(&snapshot);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        self.subscribe_graph(cx);
        cx.notify();
    }

    fn subscribe_graph(&mut self, cx: &mut Context<Self>) {
        self.cancel_graph();
        self.loading = true;
        self.error = None;

        let state = cx.global::<ClusterState>();
        let Some(client) = state.client() else {
            self.loading = false;
            self.error = Some("not connected".to_string());
            return;
        };
        let tokio_handle = state.tokio();
        let (cancel, mut cancel_rx) = watch::channel(false);
        self.graph_cancel = Some(cancel);

        cx.spawn(async move |this, cx| {
            let discover_client = client.clone();
            let endpoint = tokio::select! {
                _ = cancel_rx.changed() => return,
                result = tokio_handle.spawn(async move { prometheus::discover(&discover_client).await }) => {
                    match result {
                        Ok(result) => result,
                        Err(error) => Err(format!("Prometheus discovery task failed: {error}")),
                    }
                }
            };
            let endpoint = match endpoint {
                Ok(endpoint) => endpoint,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.loading = false;
                        this.error = Some(error);
                        cx.notify();
                    });
                    return;
                }
            };

            loop {
                let query_client = client.clone();
                let query_endpoint = endpoint.clone();
                let result = tokio::select! {
                    _ = cancel_rx.changed() => break,
                    result = tokio_handle.spawn(async move {
                        prometheus::query_traffic(&query_client, &query_endpoint).await
                    }) => match result {
                        Ok(result) => result,
                        Err(error) => Err(format!("Prometheus query task failed: {error}")),
                    },
                };
                let applied = this.update(cx, |this, cx| {
                    this.loading = false;
                    match result {
                        Ok(graph) => {
                            this.graph = graph;
                            this.error = None;
                        }
                        Err(error) => this.error = Some(error),
                    }
                    cx.notify();
                });
                if applied.is_err() {
                    break;
                }
                tokio::select! {
                    _ = cancel_rx.changed() => break,
                    _ = cx.background_executor().timer(GRAPH_REFRESH) => {}
                }
            }
        })
        .detach();
    }

    fn cancel_graph(&mut self) {
        if let Some(cancel) = self.graph_cancel.take() {
            let _ = cancel.send(true);
        }
    }

    fn cancel(&mut self) {
        if let Some(cancel) = self.namespace_cancel.take() {
            let _ = cancel.send(());
        }
        self.cancel_graph();
        self.namespaces = None;
    }
}

impl Drop for IstioTrafficViewModel {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn namespace_modes(snapshot: &Arc<StoreSnapshot>) -> BTreeMap<String, &'static str> {
    typed_objects::<Namespace>(Some(snapshot))
        .into_iter()
        .map(|namespace| {
            let labels = namespace.labels();
            let mode = if labels
                .get("istio.io/dataplane-mode")
                .is_some_and(|value| value == "ambient")
            {
                "Ambient"
            } else if labels
                .get("istio-injection")
                .is_some_and(|value| value == "enabled")
                || labels.contains_key("istio.io/rev")
            {
                "Sidecar"
            } else {
                "No mesh"
            };
            (namespace.name_any(), mode)
        })
        .collect()
}

fn typed_objects<T: 'static>(snapshot: Option<&Arc<StoreSnapshot>>) -> Vec<&T> {
    snapshot
        .map(|snapshot| {
            snapshot
                .objects()
                .iter()
                .filter_map(|record| record.typed::<T>())
                .collect()
        })
        .unwrap_or_default()
}
