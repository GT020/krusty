//! Live Istio mesh summary for the Istio overview tab.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::{AppContext as _, Context, Subscription, Window};
use k8s_openapi::api::apps::v1::{DaemonSet, Deployment};
use k8s_openapi::api::core::v1::{Namespace, Pod, Service};
use kube::ResourceExt;
use tokio::sync::watch;

use crate::cluster::ClusterState;
use crate::graph::{
    self, DestinationRuleInfo, DetailLevel, GraphInputs, GraphQuery, GraphSnapshot, LayoutSnapshot,
    NamespaceInfo, RawTelemetry, ServiceInfo, SubsetInfo, VirtualDestinationInfo, VirtualRouteInfo,
    VirtualServiceInfo, WorkloadInfo,
};
use crate::models::resources::catalog::IstioKind;
use crate::models::resources::istio::{self, IstioMeshStats, MeshResourceCount};
use crate::models::{NamespaceScope, ResourceFilter, ResourceKind, SnapshotPhase};
use crate::repository;
use crate::repository::prometheus;
use crate::repository::store::StoreSnapshot;
use crate::ui::settings::metrics::MetricsState;

const GRAPH_REFRESH: Duration = Duration::from_secs(5);
const STATS_DEBOUNCE: Duration = Duration::from_millis(100);

pub struct IstioOverviewViewModel {
    active: Arc<AtomicBool>,
    epoch: u64,
    pods: Option<Arc<StoreSnapshot>>,
    namespaces: Option<Arc<StoreSnapshot>>,
    deployments: Option<Arc<StoreSnapshot>>,
    daemonsets: Option<Arc<StoreSnapshot>>,
    resources: BTreeMap<IstioKind, Arc<StoreSnapshot>>,
    stats: Arc<IstioMeshStats>,
    error: Option<String>,
    subscriptions: Vec<repository::SnapshotSubscription>,
    pump_cancel: Option<watch::Sender<()>>,
    recompute_cancel: Option<watch::Sender<()>>,
    recompute_generation: u64,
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
            stats: Arc::new(IstioMeshStats::default()),
            error: None,
            subscriptions: Vec::new(),
            pump_cancel: None,
            recompute_cancel: None,
            recompute_generation: 0,
            cluster_sub,
        };
        this.subscribe(cx);
        this
    }

    pub fn stats_arc(&self) -> Arc<IstioMeshStats> {
        self.stats.clone()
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
        self.schedule_recompute(cx);
        cx.notify();
    }

    fn subscribe_source(
        &mut self,
        cx: &mut Context<Self>,
        source: SourceKind,
        cancel_rx: watch::Receiver<()>,
    ) {
        let kind = source.resource_kind();
        let subscription = match repository::subscribe_snapshot(cx, kind, NamespaceScope::All) {
            Ok(subscription) => subscription,
            Err(error) => {
                if self.error.is_none() {
                    self.error = Some(error);
                }
                return;
            }
        };
        let mut receiver = subscription.subscribe_changes();
        let initial = subscription.snapshot();
        if matches!(initial.phase(), SnapshotPhase::Error(_)) {
            subscription.refresh();
        }
        self.set_source(source, initial, cx);
        self.subscriptions.push(subscription);

        let mut cancel_rx = cancel_rx;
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
                    this.set_source(source, snapshot, cx);
                });
                if applied.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn set_source(
        &mut self,
        source: SourceKind,
        snapshot: Arc<StoreSnapshot>,
        cx: &mut Context<Self>,
    ) {
        let mut error_changed = false;
        if !matches!(source, SourceKind::Istio(_))
            && let SnapshotPhase::Error(message) = snapshot.phase()
            && self.error.is_none()
        {
            self.error = Some(message.clone());
            error_changed = true;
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
        self.schedule_recompute(cx);
        if error_changed {
            cx.notify();
        }
    }

    fn schedule_recompute(&mut self, cx: &mut Context<Self>) {
        self.recompute_generation = self.recompute_generation.wrapping_add(1);
        let generation = self.recompute_generation;
        if let Some(cancel) = self.recompute_cancel.take() {
            let _ = cancel.send(());
        }
        let (cancel, mut cancel_rx) = watch::channel(());
        self.recompute_cancel = Some(cancel);

        let snapshots = OverviewSnapshots {
            namespaces: self.namespaces.clone(),
            pods: self.pods.clone(),
            deployments: self.deployments.clone(),
            daemonsets: self.daemonsets.clone(),
            resources: self.resources.clone(),
        };

        cx.spawn(async move |this, cx| {
            tokio::select! {
                _ = cancel_rx.changed() => return,
                _ = cx.background_executor().timer(STATS_DEBOUNCE) => {}
            }
            if !matches!(
                this.update(cx, |this, _| this.recompute_generation == generation),
                Ok(true)
            ) {
                return;
            }
            let stats = cx
                .background_spawn(async move { snapshots.compute() })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.recompute_generation != generation || *this.stats == stats {
                    return;
                }
                this.stats = Arc::new(stats);
                cx.notify();
            });
        })
        .detach();
    }

    fn cancel_recompute(&mut self) {
        if let Some(cancel) = self.recompute_cancel.take() {
            let _ = cancel.send(());
        }
        self.recompute_generation = self.recompute_generation.wrapping_add(1);
    }

    fn cancel_pump(&mut self) {
        if let Some(cancel) = self.pump_cancel.take() {
            let _ = cancel.send(());
        }
        self.cancel_recompute();
        self.subscriptions.clear();
    }
}

#[derive(Clone)]
struct OverviewSnapshots {
    pods: Option<Arc<StoreSnapshot>>,
    namespaces: Option<Arc<StoreSnapshot>>,
    deployments: Option<Arc<StoreSnapshot>>,
    daemonsets: Option<Arc<StoreSnapshot>>,
    resources: BTreeMap<IstioKind, Arc<StoreSnapshot>>,
}

impl OverviewSnapshots {
    fn compute(&self) -> IstioMeshStats {
        let namespaces = typed_objects::<Namespace>(self.namespaces.as_ref());
        let pods = typed_objects::<Pod>(self.pods.as_ref());
        let deployments = typed_objects::<Deployment>(self.deployments.as_ref());
        let daemonsets = typed_objects::<DaemonSet>(self.daemonsets.as_ref());
        let resources = IstioKind::ALL
            .iter()
            .copied()
            .map(|kind| resource_count(kind, self.resources.get(&kind)))
            .collect();
        istio::summarize(
            namespaces.iter().copied(),
            pods.iter().copied(),
            deployments.iter().copied(),
            daemonsets.iter().copied(),
            resources,
        )
    }
}

fn resource_count(kind: IstioKind, snapshot: Option<&Arc<StoreSnapshot>>) -> MeshResourceCount {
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

impl Drop for IstioOverviewViewModel {
    fn drop(&mut self) {
        self.cancel_pump();
    }
}

pub struct IstioTrafficViewModel {
    active: Arc<AtomicBool>,
    epoch: u64,
    detail_level: DetailLevel,
    demo: bool,
    snapshots: BTreeMap<ResourceKind, Arc<StoreSnapshot>>,
    telemetry: RawTelemetry,
    graph: GraphSnapshot,
    layout: Arc<LayoutSnapshot>,
    loading: bool,
    error: Option<String>,
    generation: u64,
    subscriptions: Vec<repository::Subscription>,
    pump_cancel: Option<watch::Sender<()>>,
    graph_cancel: Option<watch::Sender<bool>>,
    metrics_revision: u64,
    #[allow(dead_code)] // held for its Drop side-effect: unsubscribes the cluster observer
    cluster_sub: Subscription,
    #[allow(dead_code)] // held for its Drop side-effect: unsubscribes the metrics observer
    metrics_sub: Subscription,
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
        let metrics_revision = cx.global::<MetricsState>().revision();
        let metrics_sub = cx.observe_global::<MetricsState>(|this, cx| {
            let revision = cx.global::<MetricsState>().revision();
            if revision == this.metrics_revision {
                return;
            }
            this.metrics_revision = revision;
            if !this.is_active() {
                return;
            }
            this.subscribe_metrics(cx);
            cx.notify();
        });
        let mut this = Self {
            active: Arc::new(AtomicBool::new(true)),
            epoch,
            detail_level: DetailLevel::Workload,
            demo: false,
            snapshots: BTreeMap::new(),
            telemetry: RawTelemetry::default(),
            graph: GraphSnapshot::default(),
            layout: Arc::new(LayoutSnapshot::default()),
            loading: false,
            error: None,
            generation: 0,
            subscriptions: Vec::new(),
            pump_cancel: None,
            graph_cancel: None,
            metrics_revision,
            cluster_sub,
            metrics_sub,
        };
        this.subscribe(cx);
        this
    }

    pub fn graph(&self) -> &GraphSnapshot {
        &self.graph
    }

    pub fn layout(&self) -> Arc<LayoutSnapshot> {
        self.layout.clone()
    }

    pub fn detail_level(&self) -> DetailLevel {
        self.detail_level
    }

    pub fn is_demo(&self) -> bool {
        self.demo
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

    pub fn set_detail_level(&mut self, level: DetailLevel, cx: &mut Context<Self>) {
        if self.detail_level == level {
            return;
        }
        self.detail_level = level;
        self.rebuild(cx);
        cx.notify();
    }

    pub fn set_demo(&mut self, demo: bool, cx: &mut Context<Self>) {
        if self.demo == demo {
            return;
        }
        self.demo = demo;
        if demo {
            self.cancel_graph();
            self.loading = false;
        } else {
            self.subscribe_metrics(cx);
        }
        self.rebuild(cx);
        cx.notify();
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
        if self.demo {
            self.rebuild(cx);
            cx.notify();
            return;
        }
        for subscription in &self.subscriptions {
            subscription.refresh();
        }
        self.subscribe_metrics(cx);
        self.rebuild(cx);
        cx.notify();
    }

    fn subscribe(&mut self, cx: &mut Context<Self>) {
        self.cancel();
        self.snapshots.clear();
        self.error = None;
        let (cancel, cancel_rx) = watch::channel(());
        self.pump_cancel = Some(cancel);

        for kind in [
            ResourceKind::Namespaces,
            ResourceKind::Pods,
            ResourceKind::Services,
            ResourceKind::Deployments,
            ResourceKind::DaemonSets,
            ResourceKind::Istio(IstioKind::VirtualServices),
            ResourceKind::Istio(IstioKind::DestinationRules),
        ] {
            self.subscribe_source(cx, kind, cancel_rx.clone());
        }
        self.subscribe_metrics(cx);
        self.rebuild(cx);
        cx.notify();
    }

    fn subscribe_source(
        &mut self,
        cx: &mut Context<Self>,
        kind: ResourceKind,
        mut cancel_rx: watch::Receiver<()>,
    ) {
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
        self.snapshots.insert(kind, receiver.borrow().clone());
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
                    this.snapshots.insert(kind, snapshot);
                    this.rebuild(cx);
                    cx.notify();
                });
                if applied.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn subscribe_metrics(&mut self, cx: &mut Context<Self>) {
        self.cancel_graph();
        if self.demo {
            self.loading = false;
            return;
        }
        self.loading = true;

        let state = cx.global::<ClusterState>();
        let Some(client) = state.client() else {
            self.loading = false;
            if self.error.is_none() {
                self.error = Some("not connected".to_string());
            }
            return;
        };
        let tokio_handle = state.tokio();
        let sources = cx.global::<MetricsState>().sources();
        if sources.is_empty() {
            self.loading = false;
            self.error = Some(
                "No Prometheus metrics sources are enabled. Enable the default source or add an exporter in Settings."
                    .to_string(),
            );
            return;
        }
        let (cancel, mut cancel_rx) = watch::channel(false);
        self.graph_cancel = Some(cancel);

        cx.spawn(async move |this, cx| {
            let discover_client = client.clone();
            let (endpoints, resolve_errors) = tokio::select! {
                _ = cancel_rx.changed() => return,
                result = tokio_handle.spawn(async move {
                    let mut endpoints = Vec::new();
                    let mut errors = Vec::new();
                    for source in sources {
                        match prometheus::resolve(&discover_client, &source).await {
                            Ok(endpoint) => {
                                if !endpoints.contains(&endpoint) {
                                    endpoints.push(endpoint);
                                }
                            }
                            Err(error) => {
                                errors.push(format!("{}: {error}", source.label()));
                            }
                        }
                    }
                    (endpoints, errors)
                }) => match result {
                    Ok(result) => result,
                    Err(error) => (
                        Vec::new(),
                        vec![format!("Metrics endpoint resolution task failed: {error}")],
                    ),
                },
            };
            if endpoints.is_empty() {
                let message = if resolve_errors.is_empty() {
                    "No Prometheus metrics sources are enabled.".to_string()
                } else {
                    resolve_errors.join("; ")
                };
                let _ = this.update(cx, |this, cx| {
                    this.loading = false;
                    if this.error.is_none() {
                        this.error = Some(message);
                    }
                    cx.notify();
                });
                return;
            }
            if !resolve_errors.is_empty() {
                tracing::warn!(
                    errors = %resolve_errors.join("; "),
                    "metrics: some configured sources could not be resolved"
                );
            }

            loop {
                let query_client = client.clone();
                let query_endpoints = endpoints.clone();
                let result = tokio::select! {
                    _ = cancel_rx.changed() => break,
                    result = tokio_handle.spawn(async move {
                        let queries = query_endpoints.into_iter().map(|endpoint| {
                            let client = query_client.clone();
                            async move {
                                let label = endpoint.label();
                                let result = prometheus::query_traffic(&client, &endpoint).await;
                                (label, result)
                            }
                        });
                        let mut merged = RawTelemetry::default();
                        let mut errors = Vec::new();
                        let mut succeeded = 0usize;
                        for (label, result) in futures::future::join_all(queries).await {
                            match result {
                                Ok(telemetry) => {
                                    succeeded += 1;
                                    merged.merge(telemetry);
                                }
                                Err(error) => errors.push(format!("{label}: {error}")),
                            }
                        }
                        if succeeded == 0 {
                            Err(errors.join("; "))
                        } else {
                            if !errors.is_empty() {
                                tracing::warn!(
                                    errors = %errors.join("; "),
                                    "metrics: some configured sources failed to query"
                                );
                            }
                            Ok(merged)
                        }
                    }) => match result {
                        Ok(result) => result,
                        Err(error) => Err(format!("Prometheus query task failed: {error}")),
                    },
                };
                let applied = this.update(cx, |this, cx| {
                    this.loading = false;
                    match result {
                        Ok(telemetry) => {
                            this.telemetry = telemetry;
                            this.error = this.resource_error();
                            this.rebuild(cx);
                        }
                        Err(error) => {
                            this.error = Some(error);
                        }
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

    fn resource_error(&self) -> Option<String> {
        for snapshot in self.snapshots.values() {
            if let SnapshotPhase::Error(message) = snapshot.phase() {
                return Some(message.clone());
            }
        }
        None
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let query = GraphQuery {
            detail_level: self.detail_level,
            window: if self.demo {
                "demo".to_string()
            } else if self.telemetry.window.is_empty() {
                prometheus::query_window().to_string()
            } else {
                self.telemetry.window.clone()
            },
            ..GraphQuery::default()
        };
        self.generation = self.generation.wrapping_add(1);
        let mut snapshot = if self.demo {
            graph::mock_snapshot(self.detail_level)
        } else {
            let inputs = self.build_inputs(cx);
            graph::build_graph(&inputs, &query)
        };
        snapshot.generation = self.generation;
        let generation = snapshot.generation;
        let layout_input = snapshot.clone();
        self.graph = snapshot;

        let task = cx.background_spawn(async move { graph::layout_graph(&layout_input) });
        cx.spawn(async move |this, cx| {
            let layout = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.layout = Arc::new(layout);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn build_inputs(&self, cx: &Context<Self>) -> GraphInputs {
        let mut inputs = GraphInputs {
            cluster_name: cx
                .global::<ClusterState>()
                .context()
                .map(str::to_string)
                .unwrap_or_else(|| "Kubernetes".to_string()),
            telemetry: self.telemetry.clone(),
            ..GraphInputs::default()
        };

        inputs.namespaces =
            typed_objects::<Namespace>(self.snapshots.get(&ResourceKind::Namespaces))
                .into_iter()
                .map(|namespace| NamespaceInfo {
                    name: namespace.name_any(),
                    labels: namespace
                        .labels()
                        .iter()
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .collect(),
                })
                .collect();

        let mut workloads = Vec::new();
        for deployment in
            typed_objects::<Deployment>(self.snapshots.get(&ResourceKind::Deployments))
        {
            let namespace = deployment.namespace().unwrap_or_default();
            let labels = deployment
                .spec
                .as_ref()
                .and_then(|spec| spec.template.metadata.as_ref())
                .and_then(|meta| meta.labels.clone())
                .unwrap_or_else(|| deployment.labels().clone());
            let desired = deployment
                .spec
                .as_ref()
                .and_then(|spec| spec.replicas)
                .unwrap_or(0)
                .max(0) as u32;
            let ready = deployment
                .status
                .as_ref()
                .and_then(|status| status.ready_replicas)
                .unwrap_or(0)
                .max(0) as u32;
            let name = deployment.name_any();
            let is_waypoint = labels.contains_key("gateway.networking.k8s.io/gateway-name")
                || labels.contains_key("istio.io/gateway-name")
                || name.contains("waypoint");
            let is_gateway =
                name.contains("gateway") || labels.contains_key("istio.io/gateway-name");
            let has_sidecar = deployment
                .spec
                .as_ref()
                .and_then(|spec| spec.template.metadata.as_ref())
                .is_some_and(|meta| {
                    meta.annotations.as_ref().is_some_and(|annotations| {
                        annotations.contains_key("sidecar.istio.io/status")
                    })
                });
            workloads.push(WorkloadInfo {
                namespace,
                name,
                kind: "Deployment".to_string(),
                ready,
                desired,
                labels: labels.into_iter().collect(),
                mesh_mode: None,
                has_sidecar,
                is_waypoint,
                is_gateway,
            });
        }
        for daemonset in typed_objects::<DaemonSet>(self.snapshots.get(&ResourceKind::DaemonSets)) {
            let namespace = daemonset.namespace().unwrap_or_default();
            let labels = daemonset
                .spec
                .as_ref()
                .and_then(|spec| spec.template.metadata.as_ref())
                .and_then(|meta| meta.labels.clone())
                .unwrap_or_else(|| daemonset.labels().clone());
            let status = daemonset.status.as_ref();
            let desired = status
                .map(|status| status.desired_number_scheduled)
                .unwrap_or(0)
                .max(0) as u32;
            let ready = status.map(|status| status.number_ready).unwrap_or(0).max(0) as u32;
            let name = daemonset.name_any();
            workloads.push(WorkloadInfo {
                namespace,
                name,
                kind: "DaemonSet".to_string(),
                ready,
                desired,
                labels: labels.into_iter().collect(),
                mesh_mode: None,
                has_sidecar: false,
                is_waypoint: false,
                is_gateway: false,
            });
        }
        inputs.workloads = workloads;

        inputs.services = typed_objects::<Service>(self.snapshots.get(&ResourceKind::Services))
            .into_iter()
            .map(|service| {
                let spec = service.spec.as_ref();
                ServiceInfo {
                    namespace: service.namespace().unwrap_or_default(),
                    name: service.name_any(),
                    cluster_ip: spec.and_then(|spec| spec.cluster_ip.clone()),
                    ports: spec
                        .and_then(|spec| spec.ports.as_ref())
                        .map(|ports| ports.iter().map(|port| port.port.max(0) as u16).collect())
                        .unwrap_or_default(),
                    selector: spec
                        .and_then(|spec| spec.selector.clone())
                        .unwrap_or_default()
                        .into_iter()
                        .collect(),
                }
            })
            .collect();

        if let Some(snapshot) = self
            .snapshots
            .get(&ResourceKind::Istio(IstioKind::VirtualServices))
        {
            inputs.virtual_services = snapshot
                .objects()
                .iter()
                .filter_map(|record| parse_virtual_service(&record.to_json()))
                .collect();
        }
        if let Some(snapshot) = self
            .snapshots
            .get(&ResourceKind::Istio(IstioKind::DestinationRules))
        {
            inputs.destination_rules = snapshot
                .objects()
                .iter()
                .filter_map(|record| parse_destination_rule(&record.to_json()))
                .collect();
        }
        if inputs.namespaces.is_empty() {
            // Flows can still introduce namespaces in the builder.
            if inputs.workloads.is_empty() && inputs.telemetry.is_empty() {
                let _ = &mut inputs;
            }
        }
        inputs
    }

    fn cancel_graph(&mut self) {
        if let Some(cancel) = self.graph_cancel.take() {
            let _ = cancel.send(true);
        }
    }

    fn cancel(&mut self) {
        if let Some(cancel) = self.pump_cancel.take() {
            let _ = cancel.send(());
        }
        self.subscriptions.clear();
        self.cancel_graph();
    }
}

impl Drop for IstioTrafficViewModel {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn parse_virtual_service(value: &serde_json::Value) -> Option<VirtualServiceInfo> {
    let namespace = value
        .pointer("/metadata/namespace")
        .and_then(serde_json::Value::as_str)?
        .to_string();
    let name = value
        .pointer("/metadata/name")
        .and_then(serde_json::Value::as_str)?
        .to_string();
    let hosts = string_array(value.pointer("/spec/hosts"));
    let gateways = string_array(value.pointer("/spec/gateways"));
    let mut routes = Vec::new();
    for key in ["http", "tcp", "tls"] {
        let Some(entries) = value
            .pointer(&format!("/spec/{key}"))
            .and_then(serde_json::Value::as_array)
        else {
            continue;
        };
        for entry in entries {
            let mut matched = Vec::new();
            if let Some(matches) = entry.get("match").and_then(serde_json::Value::as_array) {
                for item in matches {
                    if let Some(uri) = item.get("uri").and_then(serde_json::Value::as_object) {
                        for (kind, pattern) in uri {
                            if let Some(pattern) = pattern.as_str() {
                                matched.push(format!("{kind} {pattern}"));
                            }
                        }
                    }
                    if let Some(port) = item.get("port").and_then(serde_json::Value::as_u64) {
                        matched.push(format!("port {port}"));
                    }
                }
            }
            let destinations = entry
                .get("route")
                .and_then(serde_json::Value::as_array)
                .map(|routes| {
                    routes
                        .iter()
                        .filter_map(|route| {
                            let destination = route.get("destination")?;
                            let host = destination.get("host")?.as_str()?.to_string();
                            Some(VirtualDestinationInfo {
                                host,
                                subset: destination
                                    .get("subset")
                                    .and_then(serde_json::Value::as_str)
                                    .map(str::to_string),
                                port: destination
                                    .pointer("/port/number")
                                    .and_then(serde_json::Value::as_u64)
                                    .map(|port| port as u16),
                                weight: route
                                    .get("weight")
                                    .and_then(serde_json::Value::as_u64)
                                    .map(|weight| weight as u32),
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if !destinations.is_empty() {
                routes.push(VirtualRouteInfo {
                    matched,
                    destinations,
                });
            }
        }
    }
    Some(VirtualServiceInfo {
        namespace,
        name,
        hosts,
        gateways,
        routes,
    })
}

fn parse_destination_rule(value: &serde_json::Value) -> Option<DestinationRuleInfo> {
    let namespace = value
        .pointer("/metadata/namespace")
        .and_then(serde_json::Value::as_str)?
        .to_string();
    let name = value
        .pointer("/metadata/name")
        .and_then(serde_json::Value::as_str)?
        .to_string();
    let host = value
        .pointer("/spec/host")
        .and_then(serde_json::Value::as_str)?
        .to_string();
    let subsets = value
        .pointer("/spec/subsets")
        .and_then(serde_json::Value::as_array)
        .map(|subsets| {
            subsets
                .iter()
                .filter_map(|subset| {
                    let name = subset.get("name")?.as_str()?.to_string();
                    let labels = subset
                        .pointer("/labels")
                        .and_then(serde_json::Value::as_object)
                        .map(|labels| {
                            labels
                                .iter()
                                .filter_map(|(key, value)| {
                                    value.as_str().map(|value| (key.clone(), value.to_string()))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    Some(SubsetInfo { name, labels })
                })
                .collect()
        })
        .unwrap_or_default();
    let tls_mode = value
        .pointer("/spec/trafficPolicy/tls/mode")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    Some(DestinationRuleInfo {
        namespace,
        name,
        host,
        subsets,
        tls_mode,
    })
}

fn string_array(value: Option<&serde_json::Value>) -> Vec<String> {
    value
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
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
