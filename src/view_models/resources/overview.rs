//! ViewModel for the cluster overview dashboard.
//!
//! Subscribes to raw Nodes/Pods store snapshots and the cluster-wide
//! NodeMetrics stream, then derives aggregates and display rows on the
//! background executor.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::{AppContext as _, Context, Subscription, Window};
use tokio::sync::watch;

use crate::cluster::ClusterState;
use crate::models::resources::node::detail::NodeUsage;
use crate::models::resources::overview::{ClusterOverviewStats, PodHealth, is_unhealthy_pod};
use crate::models::{Item, NamespaceScope, ResourceKind};
use crate::repository;
use crate::repository::store::StoreSnapshot;

/// Coalesce bursts of node/pod/metrics updates before deriving the summary.
const OVERVIEW_DEBOUNCE: Duration = Duration::from_millis(100);
/// Rows shown in the "Pods needing attention" preview.
const UNHEALTHY_PREVIEW: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverviewNodeRow {
    pub name: String,
    pub ready: bool,
    pub pods: usize,
    pub cpu: String,
    pub memory: String,
    pub version: String,
    pub age: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverviewPodIssueRow {
    pub namespace: String,
    pub name: String,
    pub status: PodHealth,
    pub restarts: usize,
    pub age: String,
}

pub struct ClusterOverviewViewModel {
    active: Arc<AtomicBool>,
    epoch: u64,
    node_snapshot: Option<Arc<StoreSnapshot>>,
    pod_snapshot: Option<Arc<StoreSnapshot>>,
    stats: Arc<ClusterOverviewStats>,
    node_rows: Arc<[OverviewNodeRow]>,
    unhealthy: Arc<[OverviewPodIssueRow]>,
    metrics: Arc<BTreeMap<String, NodeUsage>>,
    metrics_error: Option<String>,
    metrics_generation: u64,
    nodes_sub: Option<repository::SnapshotSubscription>,
    pods_sub: Option<repository::SnapshotSubscription>,
    pump_cancel: Option<watch::Sender<()>>,
    recompute_cancel: Option<watch::Sender<()>>,
    recompute_generation: u64,
    metrics_cancel: Option<watch::Sender<bool>>,
    #[allow(dead_code)] // held for its Drop side-effect: unsubscribes the cluster observer
    cluster_sub: Subscription,
}

impl ClusterOverviewViewModel {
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
                this.cancel_metrics();
                return;
            }
            this.subscribe(cx);
            this.subscribe_metrics(cx);
        });
        let mut this = Self {
            active: Arc::new(AtomicBool::new(true)),
            epoch,
            node_snapshot: None,
            pod_snapshot: None,
            stats: Arc::new(ClusterOverviewStats::default()),
            node_rows: Arc::from(Vec::<OverviewNodeRow>::new()),
            unhealthy: Arc::from(Vec::<OverviewPodIssueRow>::new()),
            metrics: Arc::new(BTreeMap::new()),
            metrics_error: None,
            metrics_generation: 0,
            nodes_sub: None,
            pods_sub: None,
            pump_cancel: None,
            recompute_cancel: None,
            recompute_generation: 0,
            metrics_cancel: None,
            cluster_sub,
        };
        this.subscribe(cx);
        this.subscribe_metrics(cx);
        this
    }

    pub fn stats_arc(&self) -> Arc<ClusterOverviewStats> {
        self.stats.clone()
    }

    /// Nodes with metrics and pod counts already formatted off the UI thread.
    pub fn nodes(&self) -> Arc<[OverviewNodeRow]> {
        self.node_rows.clone()
    }

    /// Top unhealthy pods, already sorted and truncated for the preview.
    pub fn unhealthy_pods(&self) -> Arc<[OverviewPodIssueRow]> {
        self.unhealthy.clone()
    }

    pub fn metrics_error(&self) -> Option<&str> {
        self.metrics_error.as_deref()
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
            if self.nodes_sub.is_none() || self.pods_sub.is_none() {
                self.subscribe(cx);
                self.subscribe_metrics(cx);
                cx.notify();
                return;
            }
            if let Some(nodes) = &self.nodes_sub {
                self.node_snapshot = Some(nodes.snapshot());
            }
            if let Some(pods) = &self.pods_sub {
                self.pod_snapshot = Some(pods.snapshot());
            }
            self.schedule_recompute(cx);
            self.subscribe_metrics(cx);
            cx.notify();
        } else {
            self.cancel_recompute();
            self.cancel_metrics();
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.nodes_sub.is_none() || self.pods_sub.is_none() {
            self.subscribe(cx);
        } else {
            if let Some(nodes) = &self.nodes_sub {
                nodes.refresh();
            }
            if let Some(pods) = &self.pods_sub {
                pods.refresh();
            }
        }
        self.subscribe_metrics(cx);
        cx.notify();
    }

    /// Subscribe to the raw Nodes and Pods store snapshots.
    fn subscribe(&mut self, cx: &mut Context<Self>) {
        self.cancel_pump();
        self.nodes_sub =
            match repository::subscribe_snapshot(cx, ResourceKind::Nodes, NamespaceScope::All) {
                Ok(subscription) => Some(subscription),
                Err(_) => None,
            };
        self.pods_sub =
            match repository::subscribe_snapshot(cx, ResourceKind::Pods, NamespaceScope::All) {
                Ok(subscription) => Some(subscription),
                Err(_) => None,
            };
        self.node_snapshot = self.nodes_sub.as_ref().map(|sub| sub.snapshot());
        self.pod_snapshot = self.pods_sub.as_ref().map(|sub| sub.snapshot());
        self.schedule_recompute(cx);

        let (cancel, cancel_rx) = watch::channel(());
        self.pump_cancel = Some(cancel);
        if self.nodes_sub.is_none() && self.pods_sub.is_none() {
            cx.notify();
            return;
        }
        let active = self.active.clone();
        for (pod_update, receiver, mut cancel_rx) in [
            (
                false,
                self.nodes_sub.as_ref().map(|sub| sub.subscribe_changes()),
                cancel_rx.clone(),
            ),
            (
                true,
                self.pods_sub.as_ref().map(|sub| sub.subscribe_changes()),
                cancel_rx.clone(),
            ),
        ] {
            let Some(mut receiver) = receiver else {
                continue;
            };
            let active = active.clone();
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
                    if !active.load(Ordering::Relaxed) {
                        continue;
                    }
                    let applied = this.update(cx, |this, cx| {
                        if pod_update {
                            this.pod_snapshot = Some(snapshot);
                        } else {
                            this.node_snapshot = Some(snapshot);
                        }
                        this.schedule_recompute(cx);
                    });
                    if applied.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
        cx.notify();
    }

    fn schedule_recompute(&mut self, cx: &mut Context<Self>) {
        self.recompute_generation = self.recompute_generation.wrapping_add(1);
        let generation = self.recompute_generation;
        if let Some(cancel) = self.recompute_cancel.take() {
            let _ = cancel.send(());
        }
        let (cancel, mut cancel_rx) = watch::channel(());
        self.recompute_cancel = Some(cancel);

        let inputs = OverviewInputs {
            nodes: self.node_snapshot.clone(),
            pods: self.pod_snapshot.clone(),
            metrics: self.metrics.clone(),
        };
        cx.spawn(async move |this, cx| {
            tokio::select! {
                _ = cancel_rx.changed() => return,
                _ = cx.background_executor().timer(OVERVIEW_DEBOUNCE) => {}
            }
            if !matches!(
                this.update(cx, |this, _| this.recompute_generation == generation),
                Ok(true)
            ) {
                return;
            }
            let computed = cx.background_spawn(async move { inputs.compute() }).await;
            let _ = this.update(cx, |this, cx| {
                if this.recompute_generation != generation {
                    return;
                }
                if *this.stats == computed.stats
                    && this.node_rows.as_ref() == computed.nodes.as_ref()
                    && this.unhealthy.as_ref() == computed.unhealthy.as_ref()
                {
                    return;
                }
                this.stats = Arc::new(computed.stats);
                this.node_rows = computed.nodes;
                this.unhealthy = computed.unhealthy;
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
        self.nodes_sub = None;
        self.pods_sub = None;
    }

    fn cancel_metrics(&mut self) {
        if let Some(cancel) = self.metrics_cancel.take() {
            let _ = cancel.send(true);
        }
        self.metrics = Arc::new(BTreeMap::new());
        self.metrics_error = None;
        self.metrics_generation = self.metrics_generation.wrapping_add(1);
    }

    fn subscribe_metrics(&mut self, cx: &mut Context<Self>) {
        if !self.is_active() {
            self.cancel_metrics();
            return;
        }
        if let Some(cancel) = self.metrics_cancel.take() {
            let _ = cancel.send(true);
        }
        self.metrics = Arc::new(BTreeMap::new());
        self.metrics_error = None;
        self.metrics_generation = self.metrics_generation.wrapping_add(1);
        let generation = self.metrics_generation;
        self.schedule_recompute(cx);

        let mut subscription = match repository::resources::nodes::subscribe_metrics(cx) {
            Ok(subscription) => subscription,
            Err(error) => {
                self.metrics_error = Some(error);
                cx.notify();
                return;
            }
        };
        self.metrics_cancel = Some(subscription.cancel_handle());
        cx.spawn(async move |this, cx| {
            while let Some(update) = subscription.next().await {
                let applied = this.update(cx, |this, cx| {
                    if this.metrics_generation != generation {
                        return false;
                    }
                    let error_changed;
                    match update {
                        Ok(metrics) => {
                            error_changed = this.metrics_error.is_some();
                            this.metrics = Arc::new(metrics);
                            this.metrics_error = None;
                        }
                        Err(error) => {
                            error_changed = this.metrics_error.as_deref() != Some(error.as_str());
                            this.metrics = Arc::new(BTreeMap::new());
                            this.metrics_error = Some(error);
                        }
                    }
                    if this.is_active() {
                        this.schedule_recompute(cx);
                    }
                    if error_changed {
                        cx.notify();
                    }
                    true
                });
                if !matches!(applied, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }
}

impl Drop for ClusterOverviewViewModel {
    fn drop(&mut self) {
        self.cancel_pump();
        self.cancel_metrics();
    }
}

struct OverviewInputs {
    nodes: Option<Arc<StoreSnapshot>>,
    pods: Option<Arc<StoreSnapshot>>,
    metrics: Arc<BTreeMap<String, NodeUsage>>,
}

struct OverviewComputation {
    stats: ClusterOverviewStats,
    nodes: Arc<[OverviewNodeRow]>,
    unhealthy: Arc<[OverviewPodIssueRow]>,
}

impl OverviewInputs {
    fn compute(&self) -> OverviewComputation {
        let node_items = snapshot_items(self.nodes.as_ref());
        let pod_items = snapshot_items(self.pods.as_ref());
        let stats = ClusterOverviewStats::from_items(&node_items, &pod_items);

        let node_rows = node_items
            .iter()
            .map(|node| {
                let usage = self.metrics.get(&node.name);
                OverviewNodeRow {
                    name: node.name.clone(),
                    ready: node.status == "ready",
                    pods: stats.pods_on(&node.name),
                    cpu: usage
                        .and_then(|usage| usage.cpu_used_millicores)
                        .map(cpu_label)
                        .unwrap_or_else(|| "—".to_string()),
                    memory: usage
                        .and_then(|usage| usage.memory_used_bytes)
                        .map(memory_label)
                        .unwrap_or_else(|| "—".to_string()),
                    version: node.version.clone(),
                    age: node.age(),
                }
            })
            .collect::<Vec<_>>();

        let mut unhealthy: Vec<Arc<Item>> = pod_items
            .iter()
            .filter(|pod| is_unhealthy_pod(pod))
            .cloned()
            .collect();
        unhealthy.sort_by(|left, right| {
            left.namespace
                .cmp(&right.namespace)
                .then_with(|| left.name.cmp(&right.name))
        });
        unhealthy.truncate(UNHEALTHY_PREVIEW);
        let unhealthy_rows = unhealthy
            .iter()
            .map(|pod| OverviewPodIssueRow {
                namespace: pod.namespace.clone(),
                name: pod.name.clone(),
                status: PodHealth::from_status(&pod.status),
                restarts: pod.restarts,
                age: pod.age(),
            })
            .collect::<Vec<_>>();

        OverviewComputation {
            stats,
            nodes: Arc::from(node_rows),
            unhealthy: Arc::from(unhealthy_rows),
        }
    }
}

fn snapshot_items(snapshot: Option<&Arc<StoreSnapshot>>) -> Vec<Arc<Item>> {
    snapshot
        .map(|snapshot| {
            snapshot
                .objects()
                .iter()
                .map(|record| record.summary.clone())
                .collect()
        })
        .unwrap_or_default()
}

fn cpu_label(millicores: u64) -> String {
    if millicores >= 1_000 {
        format!("{:.1} cores", millicores as f64 / 1_000.0)
    } else {
        format!("{millicores}m")
    }
}

fn memory_label(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let bytes = bytes as f64;
    if bytes >= GIB {
        format!("{:.1} GiB", bytes / GIB)
    } else {
        format!("{:.0} MiB", bytes / MIB)
    }
}
