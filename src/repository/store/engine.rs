use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Debug;
use std::sync::Arc;
use std::time::Duration;

use futures::TryStreamExt as _;
use k8s_openapi::api::apps::v1::{DaemonSet, Deployment, ReplicaSet, StatefulSet};
use k8s_openapi::api::authorization::v1::{
    ResourceAttributes, SelfSubjectAccessReview, SelfSubjectAccessReviewSpec,
};
use k8s_openapi::api::autoscaling::v2::HorizontalPodAutoscaler;
use k8s_openapi::api::batch::v1::{CronJob, Job};
use k8s_openapi::api::coordination::v1::Lease;
use k8s_openapi::api::core::v1::{
    ConfigMap, Endpoints, Event, Namespace, Node, PersistentVolume, PersistentVolumeClaim, Pod,
    ReplicationController, Secret, Service, ServiceAccount,
};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use k8s_openapi::api::networking::v1::{Ingress, NetworkPolicy};
use k8s_openapi::api::policy::v1::PodDisruptionBudget;
use k8s_openapi::api::rbac::v1::{ClusterRole, Role, RoleBinding};
use k8s_openapi::api::storage::v1::StorageClass;
use kube::api::{Api, DynamicObject, ListParams, PostParams, WatchEvent, WatchParams};
use kube::core::{ApiResource, GroupVersionKind, NamespaceResourceScope};
use kube::{Client, Resource, ResourceExt};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::{mpsc, watch};

use crate::models::{
    Item, NamespaceScope, ObjectKey, ResourceFilter, ResourceKind, SnapshotPhase, WatchMode,
};
use crate::repository::Subscription;
use crate::repository::store::mapping::{
    cluster_role_item, config_map_item, cron_job_item, custom_item, daemon_set_item,
    deployment_item, endpoint_slice_item, endpoints_item, event_item,
    horizontal_pod_autoscaler_item, ingress_item, istio_item, job_item, lease_item, namespace_item,
    network_policy_item, node_item, pod_disruption_budget_item, pod_item, pv_item, pvc_item,
    replica_set_item, replication_controller_item, role_binding_item, role_item, secret_item,
    service_account_item, service_item, stateful_set_item, storage_class_item,
};
use crate::repository::store::{
    KubeObjectRecord, StoreData, StoreSnapshot, StoreView, StoreWatchPlan, watch_plan,
};

const EVENT_FLUSH_INTERVAL: Duration = Duration::from_secs(1);
const WATCH_TIMEOUT_SECS: u32 = 280;
const RECONNECT_DELAY: Duration = Duration::from_millis(500);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
const POLL_INTERVAL: Duration = Duration::from_secs(30);
const POLLS_PER_WATCH_RETRY: u32 = 4;
const STREAM_INITIAL_IDLE_TIMEOUT: Duration = Duration::from_secs(5);
const STREAM_INITIAL_TOTAL_TIMEOUT: Duration = Duration::from_secs(60);
const STORE_ITEM_CAP: usize = 50_000;

type ApiFactory<K> = Arc<dyn Fn(&Client, &NamespaceScope) -> Api<K> + Send + Sync>;

/// Per-kind cluster-wide watch verdicts, cached per context epoch so revisiting
/// a tab never re-probes and verdicts never leak across clusters.
pub(crate) type ProbeCache = Arc<std::sync::Mutex<HashMap<(u64, ResourceKind), bool>>>;

/// What a store needs to lazily probe cluster-wide watch permission for its
/// kind: one SelfSubjectAccessReview on first use, then the cached verdict.
#[derive(Clone)]
pub(crate) struct WatchAccess {
    kind: ResourceKind,
    epoch: u64,
    group: String,
    resource: String,
    cache: ProbeCache,
}

/// Handle used by the repository registry and by view subscriptions.
pub(crate) struct KubeObjectStoreHandle {
    commands: mpsc::UnboundedSender<Command>,
    snapshots: watch::Sender<Arc<StoreSnapshot>>,
}

/// Raw snapshot subscription for views that derive their own state and do not
/// need the sorted/filtered `StoreView` item list rebuilt for them.
pub(crate) struct SnapshotSubscription {
    rx: watch::Receiver<Arc<StoreSnapshot>>,
    refresh: Arc<dyn Fn() + Send + Sync>,
    _lease: Arc<StoreLease>,
}

impl SnapshotSubscription {
    pub(crate) fn snapshot(&self) -> Arc<StoreSnapshot> {
        self.rx.borrow().clone()
    }

    pub(crate) fn subscribe_changes(&self) -> watch::Receiver<Arc<StoreSnapshot>> {
        self.rx.clone()
    }

    pub(crate) fn refresh(&self) {
        (self.refresh)();
    }
}

impl KubeObjectStoreHandle {
    pub(crate) fn object(&self, key: &ObjectKey) -> Option<Arc<KubeObjectRecord>> {
        self.snapshots.borrow().object(key).cloned()
    }

    pub(crate) fn snapshot_receiver(&self) -> watch::Receiver<Arc<StoreSnapshot>> {
        self.snapshots.subscribe()
    }

    pub(crate) fn current_snapshot(&self) -> Arc<StoreSnapshot> {
        self.snapshots.borrow().clone()
    }

    /// Subscribe to raw store snapshots without creating a `StoreView` or a
    /// per-subscription filtering task.
    pub(crate) fn subscribe_snapshot(&self, scope: NamespaceScope) -> SnapshotSubscription {
        let _ = self.commands.send(Command::Subscribe(scope.clone()));
        let rx = self.snapshots.subscribe();
        let refresh_commands = self.commands.clone();
        let refresh = Arc::new(move || {
            let _ = refresh_commands.send(Command::Refresh);
        });
        let (cancel, _cancel_rx) = watch::channel(false);
        let lease = Arc::new(StoreLease {
            cancel,
            commands: self.commands.clone(),
            scope,
        });
        SnapshotSubscription {
            rx,
            refresh,
            _lease: lease,
        }
    }

    pub(crate) fn subscribe(
        &self,
        scope: NamespaceScope,
        filter: ResourceFilter,
        tokio: &tokio::runtime::Handle,
    ) -> Subscription {
        let _ = self.commands.send(Command::Subscribe(scope.clone()));

        let mut view = StoreView::new(scope.clone(), filter.clone());
        let current = self.snapshots.borrow().clone();
        let initial = match view.apply(&current) {
            Some(snapshot) => snapshot,
            None => view.snapshot(),
        };
        let (view_tx, view_rx) = watch::channel(initial);
        let mut store_rx = self.snapshots.subscribe();
        let (filter_tx, mut filter_rx) = watch::channel(filter);
        let (cancel, mut cancel_rx) = watch::channel(false);

        let lease = Arc::new(StoreLease {
            cancel,
            commands: self.commands.clone(),
            scope,
        });
        let (paused, paused_rx) = watch::channel(false);
        let refresh_commands = self.commands.clone();
        let refresh = Arc::new(move || {
            let _ = refresh_commands.send(Command::Refresh);
        });

        tokio.spawn(async move {
            loop {
                tokio::select! {
                    _ = cancel_rx.changed() => break,
                    result = filter_rx.changed() => {
                        if result.is_err() {
                            break;
                        }
                        let filter = filter_rx.borrow_and_update().clone();
                        if let Some(next) = view.set_filter(filter) {
                            view_tx.send_replace(next);
                        }
                    }
                    result = store_rx.changed() => {
                        if result.is_err() {
                            break;
                        }
                        let snapshot = store_rx.borrow_and_update().clone();
                        if let Some(next) = view.apply(&snapshot) {
                            view_tx.send_replace(next);
                        }
                    }
                }
            }
        });

        Subscription::new(view_rx, paused, paused_rx, filter_tx, refresh, lease)
    }
}

struct StoreLease {
    cancel: watch::Sender<bool>,
    commands: mpsc::UnboundedSender<Command>,
    scope: NamespaceScope,
}

impl Drop for StoreLease {
    fn drop(&mut self) {
        let _ = self.cancel.send(true);
        let _ = self.commands.send(Command::Unsubscribe(self.scope.clone()));
    }
}

enum Command {
    Subscribe(NamespaceScope),
    Unsubscribe(NamespaceScope),
    Refresh,
}

enum InitialStream {
    Listed { resource_version: String },
    Unsupported,
    Cancelled,
}

enum StoreEvent {
    Replace(NamespaceScope, Vec<KubeObjectRecord>),
    Upsert(KubeObjectRecord),
    Remove(ObjectKey),
    Error(NamespaceScope, String),
    WatchError(NamespaceScope, String),
    ModeChange(NamespaceScope, WatchMode),
}

struct StoreTask<K, F>
where
    K: Resource + Clone + Debug + DeserializeOwned + Serialize + Send + Sync + 'static,
    F: Fn(&K) -> Item + Copy + Send + Sync + 'static,
{
    client: Client,
    tokio: tokio::runtime::Handle,
    epoch: u64,
    kind: ResourceKind,
    access: Option<WatchAccess>,
    all_watch_denied: bool,
    data: StoreData,
    scopes: HashMap<NamespaceScope, usize>,
    plan: Option<StoreWatchPlan>,
    watches: Vec<watch::Sender<bool>>,
    watch_modes: HashMap<NamespaceScope, WatchMode>,
    events: mpsc::UnboundedSender<StoreEvent>,
    event_rx: mpsc::UnboundedReceiver<StoreEvent>,
    command_rx: mpsc::UnboundedReceiver<Command>,
    snapshots: watch::Sender<Arc<StoreSnapshot>>,
    phase: SnapshotPhase,
    mode: WatchMode,
    map: F,
    make_api: ApiFactory<K>,
}

impl<K, F> StoreTask<K, F>
where
    K: Resource
        + ResourceExt
        + Clone
        + Debug
        + DeserializeOwned
        + Serialize
        + Send
        + Sync
        + 'static
        + crate::repository::store::StoredObject,
    F: Fn(&K) -> Item + Copy + Send + Sync + 'static,
{
    async fn run(mut self) {
        let mut ticker = tokio::time::interval(EVENT_FLUSH_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await;

        loop {
            tokio::select! {
                command = self.command_rx.recv() => {
                    let Some(command) = command else { break };
                    self.handle_command(command);
                }
                event = self.event_rx.recv() => {
                    let Some(event) = event else { break };
                    self.handle_event(event);
                }
                _ = ticker.tick() => {
                    self.flush(false);
                }
            }
        }

        self.stop_watches();
    }

    fn handle_command(&mut self, command: Command) {
        match command {
            Command::Subscribe(scope) => {
                *self.scopes.entry(scope).or_default() += 1;
                self.reconcile_watches();
            }
            Command::Unsubscribe(scope) => {
                let remove = if let Some(count) = self.scopes.get_mut(&scope) {
                    if *count > 1 {
                        *count -= 1;
                        false
                    } else {
                        true
                    }
                } else {
                    false
                };
                if remove {
                    self.scopes.remove(&scope);
                }
                self.reconcile_watches();
            }
            Command::Refresh => {
                // A manual refresh re-probes access and retries the
                // cluster-wide watch: permissions may have been granted.
                self.all_watch_denied = false;
                if let Some(access) = &self.access
                    && let Ok(mut cache) = access.cache.lock()
                {
                    cache.remove(&(self.epoch, self.kind));
                }
                let plan = self.compute_plan();
                self.plan = Some(plan.clone());
                self.restart_watches(plan);
            }
        }
    }

    fn handle_event(&mut self, event: StoreEvent) {
        match event {
            StoreEvent::Replace(scope, records) => {
                let changed = match &scope {
                    NamespaceScope::All => self.data.replace_all(records),
                    NamespaceScope::One(namespace) => {
                        self.data.replace_namespace(namespace, records)
                    }
                    // Watches are always started per namespace, so a
                    // multi-namespace scope never identifies a single list.
                    NamespaceScope::Many(_) => {
                        tracing::warn!(
                            kind = ?self.kind,
                            "store: ignoring list for a multi-namespace scope"
                        );
                        false
                    }
                };
                let trimmed = self.data.trim_oldest(STORE_ITEM_CAP);
                tracing::trace!(
                    kind = ?self.kind,
                    ?scope,
                    changed,
                    trimmed,
                    "store: list replaced"
                );
                self.phase = SnapshotPhase::Ready;
                self.flush(true);
            }
            StoreEvent::Upsert(record) => {
                self.data.upsert(record);
                self.phase = SnapshotPhase::Ready;
                self.flush(false);
            }
            StoreEvent::Remove(key) => {
                self.data.remove(&key);
                self.phase = SnapshotPhase::Ready;
                self.flush(false);
            }
            StoreEvent::Error(scope, message) => {
                tracing::warn!(kind = ?self.kind, ?scope, %message, "store: list error");
                self.phase = SnapshotPhase::Error(message);
                self.flush(true);
            }
            StoreEvent::WatchError(scope, message) => {
                tracing::warn!(kind = ?self.kind, ?scope, %message, "store: watch error");
                if self.data.is_empty() {
                    self.phase = SnapshotPhase::Error(message);
                    self.flush(true);
                }
                // With data from the initial list, watch failures are
                // transient: keep serving the cached rows and retry.
            }
            StoreEvent::ModeChange(scope, mode) => {
                self.watch_modes.insert(scope.clone(), mode);
                if mode == WatchMode::Poll
                    && matches!(scope, NamespaceScope::All)
                    && !self.all_watch_denied
                {
                    // A denied cluster-wide watch must not break explicit
                    // namespace views: fall back to watching just those.
                    self.all_watch_denied = true;
                    let plan = self.compute_plan();
                    if self.plan.as_ref() != Some(&plan) {
                        tracing::info!(
                            kind = ?self.kind,
                            "store: cluster-wide watch denied, using per-namespace watches"
                        );
                        self.plan = Some(plan.clone());
                        self.restart_watches(plan);
                        return;
                    }
                }
                let polling = self
                    .watch_modes
                    .values()
                    .filter(|mode| **mode == WatchMode::Poll)
                    .count();
                let aggregate = if polling > 0 && polling == self.watches.len() {
                    WatchMode::Poll
                } else {
                    WatchMode::Watch
                };
                if aggregate != self.mode {
                    self.mode = aggregate;
                    tracing::info!(
                        kind = ?self.kind,
                        mode = ?aggregate,
                        "store: watch mode changed"
                    );
                    self.flush(true);
                }
            }
        }
    }

    fn reconcile_watches(&mut self) {
        let plan = self.compute_plan();

        if self.scopes.is_empty() {
            self.plan = Some(plan);
            self.stop_watches();
            return;
        }

        if self.plan.as_ref() != Some(&plan) {
            self.plan = Some(plan.clone());
            self.restart_watches(plan);
        } else if self.watches.is_empty() {
            self.restart_watches(plan);
        }
    }

    fn compute_plan(&self) -> StoreWatchPlan {
        if self.all_watch_denied {
            // Cluster-wide watch already failed: keep explicit namespace
            // views live on their own watches instead of polling.
            let explicit: Vec<String> = self
                .scopes
                .keys()
                .flat_map(|scope| scope.namespaces().map(str::to_string))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            if !explicit.is_empty() {
                return StoreWatchPlan::PerNamespace(explicit);
            }
        }
        watch_plan(self.scopes.keys().cloned())
    }

    fn restart_watches(&mut self, plan: StoreWatchPlan) {
        self.stop_watches();
        self.watch_modes.clear();
        if self.mode != WatchMode::Watch {
            self.mode = WatchMode::Watch;
            self.flush(true);
        }

        match plan {
            StoreWatchPlan::All => {
                self.spawn_watch(NamespaceScope::All);
            }
            StoreWatchPlan::PerNamespace(namespaces) => {
                for namespace in namespaces {
                    self.spawn_watch(NamespaceScope::One(namespace));
                }
            }
        }
    }

    fn spawn_watch(&mut self, scope: NamespaceScope) {
        let (cancel, cancel_rx) = watch::channel(false);
        let events = self.events.clone();
        let client = self.client.clone();
        let map = self.map;
        let make_api = self.make_api.clone();
        let access = self.access.clone();
        self.tokio.spawn(run_watch(
            client, scope, events, cancel_rx, map, make_api, access,
        ));
        self.watches.push(cancel);
    }

    fn stop_watches(&mut self) {
        for cancel in self.watches.drain(..) {
            let _ = cancel.send(true);
        }
    }

    fn flush(&mut self, force: bool) {
        if !force && self.data.pending() == 0 {
            return;
        }

        let snapshot = Arc::new(self.data.snapshot(self.phase.clone(), self.mode));
        tracing::trace!(
            epoch = self.epoch,
            kind = ?self.kind,
            revision = snapshot.revision(),
            objects = snapshot.objects().len(),
            "store: flush"
        );
        self.snapshots.send_replace(snapshot);
    }
}

fn bookmark_ends_initial_events(annotations: &BTreeMap<String, String>) -> bool {
    annotations
        .get("k8s.io/initial-events-end")
        .is_some_and(|value| value == "true")
}

async fn stream_initial<K, F>(
    api: &Api<K>,
    scope: &NamespaceScope,
    events: &mpsc::UnboundedSender<StoreEvent>,
    cancel: &mut watch::Receiver<bool>,
    map: F,
) -> InitialStream
where
    K: Resource
        + ResourceExt
        + Clone
        + Debug
        + DeserializeOwned
        + Serialize
        + Send
        + Sync
        + 'static
        + crate::repository::store::StoredObject,
    F: Fn(&K) -> Item + Copy + Send + Sync + 'static,
{
    let params = WatchParams::streaming_lists().timeout(WATCH_TIMEOUT_SECS);
    let watched = tokio::select! {
        _ = cancel.changed() => return InitialStream::Cancelled,
        result = api.watch(&params, "") => result,
    };
    let mut stream = match watched {
        Ok(stream) => Box::pin(stream),
        Err(_) => return InitialStream::Unsupported,
    };

    let mut records: BTreeMap<ObjectKey, KubeObjectRecord> = BTreeMap::new();
    let mut resource_version = String::new();
    let total_deadline = tokio::time::Instant::now() + STREAM_INITIAL_TOTAL_TIMEOUT;
    let mut idle_deadline = tokio::time::Instant::now() + STREAM_INITIAL_IDLE_TIMEOUT;

    loop {
        let deadline = total_deadline.min(idle_deadline);
        tokio::select! {
            _ = cancel.changed() => return InitialStream::Cancelled,
            _ = tokio::time::sleep_until(deadline) => {
                return InitialStream::Unsupported;
            }
            event = stream.try_next() => match event {
                Ok(Some(WatchEvent::Added(object) | WatchEvent::Modified(object))) => {
                    idle_deadline =
                        tokio::time::Instant::now() + STREAM_INITIAL_IDLE_TIMEOUT;
                    if let Some(version) = object.resource_version() {
                        resource_version = version;
                    }
                    let record = KubeObjectRecord::new(object.clone(), map(&object));
                    records.insert(record.key.clone(), record);
                }
                Ok(Some(WatchEvent::Deleted(object))) => {
                    idle_deadline =
                        tokio::time::Instant::now() + STREAM_INITIAL_IDLE_TIMEOUT;
                    if let Some(version) = object.resource_version() {
                        resource_version = version;
                    }
                    records.remove(&ObjectKey::new(
                        object.namespace().unwrap_or_default(),
                        object.name_any(),
                    ));
                }
                Ok(Some(WatchEvent::Bookmark(bookmark))) => {
                    if !bookmark.metadata.resource_version.is_empty() {
                        resource_version = bookmark.metadata.resource_version.clone();
                    }
                    if !bookmark_ends_initial_events(&bookmark.metadata.annotations) {
                        return InitialStream::Unsupported;
                    }
                    if events
                        .send(StoreEvent::Replace(
                            scope.clone(),
                            records.into_values().collect(),
                        ))
                        .is_err()
                    {
                        return InitialStream::Cancelled;
                    }
                    return InitialStream::Listed { resource_version };
                }
                Ok(Some(WatchEvent::Error(_))) => return InitialStream::Unsupported,
                Ok(None) | Err(_) => return InitialStream::Unsupported,
            }
        }
    }
}

async fn run_watch<K, F>(
    client: Client,
    scope: NamespaceScope,
    events: mpsc::UnboundedSender<StoreEvent>,
    mut cancel: watch::Receiver<bool>,
    map: F,
    make_api: ApiFactory<K>,
    access: Option<WatchAccess>,
) where
    K: Resource
        + ResourceExt
        + Clone
        + Debug
        + DeserializeOwned
        + Serialize
        + Send
        + Sync
        + 'static
        + crate::repository::store::StoredObject,
    F: Fn(&K) -> Item + Copy + Send + Sync + 'static,
{
    let api = make_api(&client, &scope);
    let mut resource_version = String::new();
    let mut need_list = true;
    let mut stream_initial_disabled = false;
    let mut failures: u32 = 0;
    let mut polling = false;
    let mut reported_polling = false;
    let mut poll_cycles: u32 = 0;

    // Lazy per-kind probe: the first cluster-wide watch for a kind checks the
    // permission once and caches the verdict. A denied kind skips the doomed
    // watch entirely and polls instead.
    if let Some(access) = &access
        && matches!(scope, NamespaceScope::All)
    {
        let cached = access
            .cache
            .lock()
            .ok()
            .and_then(|cache| cache.get(&(access.epoch, access.kind)).copied());
        let allowed = match cached {
            Some(allowed) => allowed,
            None => {
                let probed = tokio::select! {
                    _ = cancel.changed() => return,
                    result = probe_watch(&client, access) => result,
                };
                if let Some(allowed) = probed
                    && let Ok(mut cache) = access.cache.lock()
                {
                    cache.insert((access.epoch, access.kind), allowed);
                }
                // A failed probe stays optimistic: try the watch anyway.
                probed.unwrap_or(true)
            }
        };
        if !allowed {
            tracing::info!(?scope, kind = ?access.kind, "store: cluster-wide watch denied, polling");
            polling = true;
            stream_initial_disabled = true;
            reported_polling = true;
            let _ = events.send(StoreEvent::ModeChange(scope.clone(), WatchMode::Poll));
        }
    }

    loop {
        if need_list {
            let mut streamed = false;
            if !stream_initial_disabled {
                match stream_initial(&api, &scope, &events, &mut cancel, map).await {
                    InitialStream::Listed {
                        resource_version: version,
                    } => {
                        tracing::debug!(?scope, "store: initial state came from a streaming list");
                        resource_version = version;
                        need_list = false;
                        streamed = true;
                    }
                    InitialStream::Unsupported => {
                        tracing::debug!(
                            ?scope,
                            "store: streaming list unsupported, falling back to list"
                        );
                        stream_initial_disabled = true;
                    }
                    InitialStream::Cancelled => return,
                }
            }

            if !streamed {
                let params = ListParams::default();
                let listed = tokio::select! {
                    _ = cancel.changed() => return,
                    result = api.list(&params) => result,
                };

                match listed {
                    Ok(list) => {
                        if let Some(version) = list.metadata.resource_version {
                            resource_version = version;
                        }
                        let records = list
                            .items
                            .iter()
                            .map(|object| KubeObjectRecord::new(object.clone(), map(object)))
                            .collect();
                        if events
                            .send(StoreEvent::Replace(scope.clone(), records))
                            .is_err()
                        {
                            return;
                        }
                        need_list = false;
                    }
                    Err(error) => {
                        let message = format!("Could not list resources: {error}");
                        let _ = events.send(StoreEvent::Error(scope.clone(), message));
                        failures = failures.saturating_add(1);
                        // In polling mode the list itself is the poll; keep the
                        // steady poll cadence instead of the retry backoff.
                        let delay = if polling {
                            POLL_INTERVAL
                        } else {
                            retry_delay(failures)
                        };
                        if !sleep_or_cancel(&mut cancel, delay).await {
                            return;
                        }
                        continue;
                    }
                }
            }
            failures = 0;
        }

        if polling {
            // The watch is denied: keep the view fresh by re-listing and
            // periodically probe whether a watch became possible.
            if !sleep_or_cancel(&mut cancel, POLL_INTERVAL).await {
                return;
            }
            poll_cycles += 1;
            need_list = true;
            if poll_cycles >= POLLS_PER_WATCH_RETRY {
                poll_cycles = 0;
                polling = false;
                if let Some(access) = &access {
                    // Re-probe rather than blindly retry a denied watch.
                    let probed = tokio::select! {
                        _ = cancel.changed() => return,
                        result = probe_watch(&client, access) => result,
                    };
                    match probed {
                        Some(true) => {
                            if let Ok(mut cache) = access.cache.lock() {
                                cache.insert((access.epoch, access.kind), true);
                            }
                            tracing::info!(?scope, "store: watch probe now allows, going live");
                        }
                        // Still denied: stay polling. `need_list` keeps the
                        // re-list cadence going.
                        Some(false) => polling = true,
                        // Probe failed: give the watch itself a chance.
                        None => {}
                    }
                }
            }
            continue;
        }

        let params = WatchParams::default().timeout(WATCH_TIMEOUT_SECS);
        let watched = tokio::select! {
            _ = cancel.changed() => return,
            result = api.watch(&params, &resource_version) => result,
        };

        let mut stream = match watched {
            Ok(stream) => {
                failures = 0;
                if reported_polling {
                    reported_polling = false;
                    let _ = events.send(StoreEvent::ModeChange(scope.clone(), WatchMode::Watch));
                }
                Box::pin(stream)
            }
            Err(error) => {
                let message = format!("Could not watch resources: {error}");
                let _ = events.send(StoreEvent::WatchError(scope.clone(), message));
                if is_unrecoverable(&error) {
                    tracing::info!(?scope, "store: watch denied, falling back to polling");
                    polling = true;
                    poll_cycles = 0;
                    if !reported_polling {
                        reported_polling = true;
                        let _ = events.send(StoreEvent::ModeChange(scope.clone(), WatchMode::Poll));
                    }
                    continue;
                }
                failures = failures.saturating_add(1);
                if !sleep_or_cancel(&mut cancel, retry_delay(failures)).await {
                    return;
                }
                continue;
            }
        };

        let mut relist = false;
        let mut denied = false;
        loop {
            let event = tokio::select! {
                _ = cancel.changed() => return,
                event = stream.try_next() => event,
            };

            match event {
                Ok(Some(WatchEvent::Added(object) | WatchEvent::Modified(object))) => {
                    if let Some(version) = object.resource_version() {
                        resource_version = version;
                    }
                    if events
                        .send(StoreEvent::Upsert(KubeObjectRecord::new(
                            object.clone(),
                            map(&object),
                        )))
                        .is_err()
                    {
                        return;
                    }
                }
                Ok(Some(WatchEvent::Deleted(object))) => {
                    if let Some(version) = object.resource_version() {
                        resource_version = version;
                    }
                    let key =
                        ObjectKey::new(object.namespace().unwrap_or_default(), object.name_any());
                    if events.send(StoreEvent::Remove(key)).is_err() {
                        return;
                    }
                }
                Ok(Some(WatchEvent::Bookmark(bookmark))) => {
                    resource_version = bookmark.metadata.resource_version;
                }
                Ok(Some(WatchEvent::Error(status))) => {
                    relist =
                        status.code == 410 || status.reason == "Expired" || status.reason == "Gone";
                    if relist {
                        tracing::debug!(code = status.code, "store: watch expired, relisting");
                    } else {
                        let message = format!("Watch error ({}): {}", status.code, status.message);
                        let _ = events.send(StoreEvent::WatchError(scope.clone(), message));
                        denied = status.code == 403 || status.code == 404;
                    }
                    break;
                }
                Ok(None) => break,
                Err(error) => {
                    let message = format!("Watch stream failed: {error}");
                    let _ = events.send(StoreEvent::WatchError(scope.clone(), message));
                    if is_unrecoverable(&error) {
                        denied = true;
                    } else {
                        failures = failures.saturating_add(1);
                    }
                    break;
                }
            }
        }

        if denied {
            // Permission and existence errors cannot be fixed by reconnecting.
            // Poll instead so the view stays as fresh as RBAC allows.
            tracing::info!(?scope, "store: watch denied, falling back to polling");
            polling = true;
            poll_cycles = 0;
            if !reported_polling {
                reported_polling = true;
                let _ = events.send(StoreEvent::ModeChange(scope.clone(), WatchMode::Poll));
            }
            continue;
        }

        if relist {
            need_list = true;
        }

        let delay = if failures == 0 {
            RECONNECT_DELAY
        } else {
            retry_delay(failures)
        };
        if !sleep_or_cancel(&mut cancel, delay).await {
            return;
        }
    }
}

fn is_unrecoverable(error: &kube::Error) -> bool {
    matches!(error, kube::Error::Api(response) if response.code == 403 || response.code == 404)
}

/// Ask the API server whether this identity may watch the kind cluster-wide.
/// Returns `None` when the review itself fails: a failed probe must not block
/// a watch that might work, and is not cached.
async fn probe_watch(client: &Client, access: &WatchAccess) -> Option<bool> {
    let review = SelfSubjectAccessReview {
        spec: SelfSubjectAccessReviewSpec {
            resource_attributes: Some(ResourceAttributes {
                verb: Some("watch".to_string()),
                group: Some(access.group.clone()),
                resource: Some(access.resource.clone()),
                ..Default::default()
            }),
            ..Default::default()
        },
        ..Default::default()
    };
    let api: Api<SelfSubjectAccessReview> = Api::all(client.clone());
    match api.create(&PostParams::default(), &review).await {
        Ok(review) => Some(
            review
                .status
                .as_ref()
                .map(|status| status.allowed)
                .unwrap_or(false),
        ),
        Err(error) => {
            tracing::warn!(%error, "store: watch probe failed, staying optimistic");
            None
        }
    }
}

/// Transient failures back off exponentially from `RECONNECT_DELAY` up to
/// `BACKOFF_MAX`, with ±25% jitter so kinds failing together do not retry in
/// lockstep. The wall clock provides the entropy, avoiding an RNG dependency.
fn retry_delay(failures: u32) -> Duration {
    let shift = failures.saturating_sub(1).min(7);
    let base = (RECONNECT_DELAY * (1u32 << shift)).min(BACKOFF_MAX);
    let base_millis = base.as_millis() as u64;
    let spread = base_millis / 4 + 1;
    let jitter = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| u64::from(duration.subsec_nanos()))
        .unwrap_or(0)
        % (2 * spread);
    Duration::from_millis(base_millis - spread + jitter).min(BACKOFF_MAX)
}

async fn sleep_or_cancel(cancel: &mut watch::Receiver<bool>, duration: Duration) -> bool {
    tokio::select! {
        _ = cancel.changed() => false,
        _ = tokio::time::sleep(duration) => true,
    }
}

/// Spawn the store for one kind. The typed match mirrors the existing watcher
/// dispatch and keeps built-in kinds on their concrete Kubernetes types.
pub(crate) fn spawn(
    kind: ResourceKind,
    client: Client,
    tokio: tokio::runtime::Handle,
    epoch: u64,
    probe_cache: ProbeCache,
) -> Option<Arc<KubeObjectStoreHandle>> {
    // Only namespaced kinds can fall back to per-namespace watches, so only
    // they probe cluster-wide watch permission.
    let access = kind.is_namespaced().then(|| {
        let resource = crate::repository::resources::detail::api_resource(kind);
        WatchAccess {
            kind,
            epoch,
            group: resource.group,
            resource: resource.plural,
            cache: probe_cache,
        }
    });
    match kind {
        ResourceKind::Pods => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            pod_item,
            namespaced_api::<Pod>,
        )),
        ResourceKind::Deployments => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            deployment_item,
            namespaced_api::<Deployment>,
        )),
        ResourceKind::StatefulSets => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            stateful_set_item,
            namespaced_api::<StatefulSet>,
        )),
        ResourceKind::ReplicaSets => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            replica_set_item,
            namespaced_api::<ReplicaSet>,
        )),
        ResourceKind::ReplicationControllers => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            replication_controller_item,
            namespaced_api::<ReplicationController>,
        )),
        ResourceKind::DaemonSets => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            daemon_set_item,
            namespaced_api::<DaemonSet>,
        )),
        ResourceKind::Jobs => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            job_item,
            namespaced_api::<Job>,
        )),
        ResourceKind::CronJobs => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            cron_job_item,
            namespaced_api::<CronJob>,
        )),
        ResourceKind::HorizontalPodAutoscalers => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            horizontal_pod_autoscaler_item,
            namespaced_api::<HorizontalPodAutoscaler>,
        )),
        ResourceKind::PodDisruptionBudgets => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            pod_disruption_budget_item,
            namespaced_api::<PodDisruptionBudget>,
        )),
        ResourceKind::Services => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            service_item,
            namespaced_api::<Service>,
        )),
        ResourceKind::Ingresses => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            ingress_item,
            namespaced_api::<Ingress>,
        )),
        ResourceKind::Endpoints => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            endpoints_item,
            namespaced_api::<Endpoints>,
        )),
        ResourceKind::EndpointSlices => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            endpoint_slice_item,
            namespaced_api::<EndpointSlice>,
        )),
        ResourceKind::NetworkPolicies => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            network_policy_item,
            namespaced_api::<NetworkPolicy>,
        )),
        ResourceKind::PersistentVolumeClaims => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            pvc_item,
            namespaced_api::<PersistentVolumeClaim>,
        )),
        ResourceKind::StorageClasses => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            storage_class_item,
            cluster_api::<StorageClass>,
        )),
        ResourceKind::ConfigMaps => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            config_map_item,
            namespaced_api::<ConfigMap>,
        )),
        ResourceKind::Secrets => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            secret_item,
            namespaced_api::<Secret>,
        )),
        ResourceKind::ServiceAccounts => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            service_account_item,
            namespaced_api::<ServiceAccount>,
        )),
        ResourceKind::PersistentVolumes => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            pv_item,
            cluster_api::<PersistentVolume>,
        )),
        ResourceKind::Namespaces => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            namespace_item,
            cluster_api::<Namespace>,
        )),
        ResourceKind::Nodes => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            node_item,
            cluster_api::<Node>,
        )),
        ResourceKind::Leases => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            lease_item,
            namespaced_api::<Lease>,
        )),
        ResourceKind::Events => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            event_item,
            namespaced_api::<Event>,
        )),
        ResourceKind::ClusterRoles => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            cluster_role_item,
            cluster_api::<ClusterRole>,
        )),
        ResourceKind::Roles => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            role_item,
            namespaced_api::<Role>,
        )),
        ResourceKind::RoleBindings => Some(spawn_typed(
            kind,
            client,
            tokio,
            epoch,
            access.clone(),
            role_binding_item,
            namespaced_api::<RoleBinding>,
        )),
        ResourceKind::Custom(index) => {
            let def = crate::models::resources::catalog::custom_def(index)?;
            let resource = ApiResource::from_gvk_with_plural(
                &GroupVersionKind::gvk(&def.group, &def.version, &def.kind),
                &def.plural,
            );
            let make_api = move |client: &Client, scope: &NamespaceScope| match scope {
                NamespaceScope::All => Api::<DynamicObject>::all_with(client.clone(), &resource),
                NamespaceScope::One(namespace) => {
                    Api::<DynamicObject>::namespaced_with(client.clone(), namespace, &resource)
                }
                // The store starts one watch per namespace for multi-namespace
                // scopes, so this arm is only a compile-time fallback.
                NamespaceScope::Many(namespaces) => Api::<DynamicObject>::namespaced_with(
                    client.clone(),
                    namespaces.first().map(String::as_str).unwrap_or_default(),
                    &resource,
                ),
            };
            Some(spawn_typed(
                kind,
                client,
                tokio,
                epoch,
                access.clone(),
                custom_item,
                make_api,
            ))
        }
        ResourceKind::Istio(istio_kind) => {
            let resource = ApiResource::from_gvk_with_plural(
                &GroupVersionKind::gvk(istio_kind.group(), istio_kind.version(), istio_kind.kind()),
                istio_kind.plural(),
            );
            let make_api = move |client: &Client, scope: &NamespaceScope| match scope {
                NamespaceScope::All => Api::<DynamicObject>::all_with(client.clone(), &resource),
                NamespaceScope::One(namespace) => {
                    Api::<DynamicObject>::namespaced_with(client.clone(), namespace, &resource)
                }
                NamespaceScope::Many(namespaces) => Api::<DynamicObject>::namespaced_with(
                    client.clone(),
                    namespaces.first().map(String::as_str).unwrap_or_default(),
                    &resource,
                ),
            };
            Some(spawn_typed(
                kind,
                client,
                tokio,
                epoch,
                access.clone(),
                move |object: &DynamicObject| istio_item(istio_kind, object),
                make_api,
            ))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_typed<K, F, M>(
    kind: ResourceKind,
    client: Client,
    tokio: tokio::runtime::Handle,
    epoch: u64,
    access: Option<WatchAccess>,
    map: F,
    make_api: M,
) -> Arc<KubeObjectStoreHandle>
where
    K: Resource
        + ResourceExt
        + Clone
        + Debug
        + DeserializeOwned
        + Serialize
        + Send
        + Sync
        + 'static
        + crate::repository::store::StoredObject,
    F: Fn(&K) -> Item + Copy + Send + Sync + 'static,
    M: Fn(&Client, &NamespaceScope) -> Api<K> + Send + Sync + 'static,
{
    let mut data = StoreData::new();
    let initial = Arc::new(data.snapshot(SnapshotPhase::Loading, WatchMode::Watch));
    let (snapshots, _) = watch::channel(initial);
    let (commands, command_rx) = mpsc::unbounded_channel();
    let (events, event_rx) = mpsc::unbounded_channel();

    let handle = Arc::new(KubeObjectStoreHandle {
        commands: commands.clone(),
        snapshots: snapshots.clone(),
    });

    let task = StoreTask {
        client,
        tokio: tokio.clone(),
        epoch,
        kind,
        access,
        all_watch_denied: false,
        data,
        scopes: HashMap::new(),
        plan: None,
        watches: Vec::new(),
        watch_modes: HashMap::new(),
        events: events.clone(),
        event_rx,
        command_rx,
        snapshots,
        phase: SnapshotPhase::Loading,
        mode: WatchMode::Watch,
        map,
        make_api: Arc::new(make_api),
    };
    tokio.spawn(task.run());

    handle
}

fn namespaced_api<K>(client: &Client, scope: &NamespaceScope) -> Api<K>
where
    K: Resource<Scope = NamespaceResourceScope, DynamicType = ()>
        + Clone
        + Debug
        + DeserializeOwned
        + Send
        + 'static,
{
    match scope {
        NamespaceScope::All => Api::<K>::all(client.clone()),
        NamespaceScope::One(namespace) => Api::<K>::namespaced(client.clone(), namespace),
        // The store starts one watch per namespace for multi-namespace scopes,
        // so this arm is only a compile-time fallback.
        NamespaceScope::Many(namespaces) => Api::<K>::namespaced(
            client.clone(),
            namespaces.first().map(String::as_str).unwrap_or_default(),
        ),
    }
}

fn cluster_api<K>(client: &Client, _: &NamespaceScope) -> Api<K>
where
    K: Resource<DynamicType = ()> + Clone + Debug + DeserializeOwned + Send + 'static,
{
    Api::<K>::all(client.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn namespaces_task() -> (
        StoreTask<Namespace, fn(&Namespace) -> Item>,
        watch::Receiver<Arc<StoreSnapshot>>,
    ) {
        // Leaked so the runtime outlives the watch tasks the store spawns.
        let runtime: &'static tokio::runtime::Runtime =
            Box::leak(Box::new(tokio::runtime::Runtime::new().expect("runtime")));
        let _guard = runtime.enter();
        let config = kube::Config::new("http://127.0.0.1:1".parse().expect("uri"));
        let client = Client::try_from(config).expect("client");
        let mut data = StoreData::new();
        let initial = Arc::new(data.snapshot(SnapshotPhase::Loading, WatchMode::Watch));
        let (snapshots, snapshot_rx) = watch::channel(initial);
        let (_commands, command_rx) = mpsc::unbounded_channel();
        let (events, event_rx) = mpsc::unbounded_channel();
        let make_api: ApiFactory<Namespace> = Arc::new(cluster_api::<Namespace>);
        let task = StoreTask {
            client,
            tokio: runtime.handle().clone(),
            epoch: 1,
            kind: ResourceKind::Namespaces,
            access: None,
            all_watch_denied: false,
            data,
            scopes: HashMap::new(),
            plan: None,
            watches: Vec::new(),
            watch_modes: HashMap::new(),
            events,
            event_rx,
            command_rx,
            snapshots,
            phase: SnapshotPhase::Loading,
            mode: WatchMode::Watch,
            map: namespace_item as fn(&Namespace) -> Item,
            make_api,
        };
        (task, snapshot_rx)
    }

    #[test]
    fn denied_cluster_watch_marks_the_snapshot_polling() {
        let (mut task, snapshot_rx) = namespaces_task();
        task.handle_command(Command::Subscribe(NamespaceScope::All));
        assert_eq!(task.watches.len(), 1);

        task.handle_event(StoreEvent::ModeChange(NamespaceScope::All, WatchMode::Poll));

        assert_eq!(snapshot_rx.borrow().mode(), WatchMode::Poll);
    }

    #[test]
    fn denied_cluster_watch_falls_back_to_explicit_namespace_watches() {
        let (mut task, _rx) = namespaces_task();
        task.handle_command(Command::Subscribe(NamespaceScope::All));
        task.handle_command(Command::Subscribe(NamespaceScope::One("ns-1".into())));
        assert_eq!(task.plan, Some(StoreWatchPlan::All));

        task.handle_event(StoreEvent::ModeChange(NamespaceScope::All, WatchMode::Poll));

        assert_eq!(
            task.plan,
            Some(StoreWatchPlan::PerNamespace(vec!["ns-1".into()]))
        );
        assert_eq!(task.watches.len(), 1);
    }

    #[test]
    fn only_the_initial_events_bookmark_ends_the_stream() {
        let mut annotations = BTreeMap::new();
        assert!(!bookmark_ends_initial_events(&annotations));

        annotations.insert("k8s.io/initial-events-end".into(), "false".into());
        assert!(!bookmark_ends_initial_events(&annotations));

        annotations.insert("k8s.io/initial-events-end".into(), "true".into());
        assert!(bookmark_ends_initial_events(&annotations));
    }

    #[test]
    fn only_forbidden_and_missing_api_errors_are_unrecoverable() {
        for code in [403, 404] {
            let error = kube::Error::Api(Box::new(kube::core::Status {
                code,
                ..Default::default()
            }));
            assert!(is_unrecoverable(&error), "code {code}");
        }

        let transient = kube::Error::Api(Box::new(kube::core::Status {
            code: 500,
            ..Default::default()
        }));
        assert!(!is_unrecoverable(&transient));
    }

    #[test]
    fn retry_delay_stays_within_its_bounds() {
        let first = retry_delay(1);
        assert!(
            (Duration::from_millis(300)..=Duration::from_millis(700)).contains(&first),
            "first retry was {first:?}"
        );

        for failures in [2, 8, 20, u32::MAX] {
            let delay = retry_delay(failures);
            assert!(delay >= Duration::from_millis(100), "failures {failures}");
            assert!(delay <= BACKOFF_MAX, "failures {failures}: {delay:?}");
        }
    }
}
