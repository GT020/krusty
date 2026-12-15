//! Builds a hierarchical graph snapshot from Kubernetes/Istio configuration and
//! observed traffic telemetry.

use std::collections::{BTreeMap, BTreeSet, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};

use super::model::*;
use super::telemetry::{FlowSample, RawTelemetry, aggregate, service_short_name};

#[derive(Clone, Debug, Default)]
pub struct NamespaceInfo {
    pub name: String,
    pub labels: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default)]
pub struct WorkloadInfo {
    pub namespace: String,
    pub name: String,
    pub kind: String,
    pub ready: u32,
    pub desired: u32,
    pub labels: BTreeMap<String, String>,
    pub mesh_mode: Option<MeshMode>,
    pub has_sidecar: bool,
    pub is_waypoint: bool,
    pub is_gateway: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ServiceInfo {
    pub namespace: String,
    pub name: String,
    pub cluster_ip: Option<String>,
    pub ports: Vec<u16>,
    pub selector: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default)]
pub struct VirtualDestinationInfo {
    pub host: String,
    pub subset: Option<String>,
    pub port: Option<u16>,
    pub weight: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct VirtualRouteInfo {
    pub matched: Vec<String>,
    pub destinations: Vec<VirtualDestinationInfo>,
}

#[derive(Clone, Debug, Default)]
pub struct VirtualServiceInfo {
    pub namespace: String,
    pub name: String,
    #[allow(dead_code)]
    pub hosts: Vec<String>,
    #[allow(dead_code)]
    pub gateways: Vec<String>,
    pub routes: Vec<VirtualRouteInfo>,
}

#[derive(Clone, Debug, Default)]
pub struct SubsetInfo {
    pub name: String,
    pub labels: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default)]
pub struct DestinationRuleInfo {
    pub namespace: String,
    pub name: String,
    pub host: String,
    pub subsets: Vec<SubsetInfo>,
    pub tls_mode: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct GraphInputs {
    pub cluster_name: String,
    pub namespaces: Vec<NamespaceInfo>,
    pub workloads: Vec<WorkloadInfo>,
    pub services: Vec<ServiceInfo>,
    pub virtual_services: Vec<VirtualServiceInfo>,
    pub destination_rules: Vec<DestinationRuleInfo>,
    pub telemetry: RawTelemetry,
}

pub fn build_graph(inputs: &GraphInputs, query: &GraphQuery) -> GraphSnapshot {
    let mut builder = Builder::new(inputs, query);
    let flows = aggregate(&inputs.telemetry);
    builder.build_namespaces(&flows);
    match query.detail_level {
        DetailLevel::Namespace => {}
        DetailLevel::App => builder.build_app_nodes(),
        DetailLevel::Service => builder.build_service_nodes(),
        DetailLevel::Workload => {
            builder.build_workload_nodes();
            builder.build_service_nodes();
        }
    }
    builder.build_traffic_edges(&flows);
    if query.detail_level == DetailLevel::Workload {
        builder.build_service_edges();
    }
    builder.apply_virtual_services();
    builder.finish()
}

struct Builder<'a> {
    inputs: &'a GraphInputs,
    query: &'a GraphQuery,
    cluster: String,
    nodes: Vec<GraphNode>,
    node_map: BTreeMap<NodeKey, NodeId>,
    namespace_nodes: BTreeMap<String, NodeId>,
    namespace_mesh: BTreeMap<String, NodeMeshInfo>,
    workload_nodes: BTreeMap<(String, String), NodeId>,
    service_nodes: BTreeMap<(String, String), NodeId>,
    app_nodes: BTreeMap<(String, String), NodeId>,
    edge_map: BTreeMap<(NodeId, NodeId), EdgeId>,
    edges: Vec<GraphEdge>,
    root: Option<NodeId>,
}

impl<'a> Builder<'a> {
    fn new(inputs: &'a GraphInputs, query: &'a GraphQuery) -> Self {
        let cluster = if inputs.cluster_name.trim().is_empty() {
            "Kubernetes".to_string()
        } else {
            inputs.cluster_name.clone()
        };
        Self {
            inputs,
            query,
            cluster,
            nodes: Vec::new(),
            node_map: BTreeMap::new(),
            namespace_nodes: BTreeMap::new(),
            namespace_mesh: BTreeMap::new(),
            workload_nodes: BTreeMap::new(),
            service_nodes: BTreeMap::new(),
            app_nodes: BTreeMap::new(),
            edge_map: BTreeMap::new(),
            edges: Vec::new(),
            root: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn intern(
        &mut self,
        key: NodeKey,
        role: NodeRole,
        label: String,
        cluster: Option<String>,
        namespace: Option<String>,
        parent: Option<NodeId>,
        mesh: NodeMeshInfo,
        health: Health,
        badges: Vec<Badge>,
        is_control_plane: bool,
    ) -> NodeId {
        if let Some(id) = self.node_map.get(&key) {
            return *id;
        }
        let id = NodeId(self.nodes.len() as u32);
        let node = GraphNode {
            id,
            key: key.clone(),
            role,
            label,
            cluster,
            namespace,
            parent,
            children: Vec::new(),
            mesh,
            health,
            badges,
            is_control_plane,
        };
        self.nodes.push(node);
        self.node_map.insert(key, id);
        if let Some(parent) = parent
            && let Some(parent_node) = self.nodes.get_mut(parent.0 as usize)
            && !parent_node.children.contains(&id)
        {
            parent_node.children.push(id);
        }
        id
    }

    fn intern_cluster(&mut self) -> NodeId {
        if let Some(root) = self.root {
            return root;
        }
        let key = NodeKey::Cluster {
            cluster: self.cluster.clone(),
        };
        let root = self.intern(
            key,
            NodeRole::Container(ContainerKind::Cluster),
            self.cluster.clone(),
            Some(self.cluster.clone()),
            None,
            None,
            NodeMeshInfo::default(),
            Health::NotApplicable,
            Vec::new(),
            false,
        );
        self.root = Some(root);
        root
    }

    fn ensure_namespace(&mut self, namespace: &str) -> NodeId {
        if let Some(id) = self.namespace_nodes.get(namespace) {
            return *id;
        }
        let root = self.intern_cluster();
        let key = NodeKey::Namespace {
            cluster: self.cluster.clone(),
            namespace: namespace.to_string(),
        };
        let mesh = self
            .namespace_mesh
            .get(namespace)
            .cloned()
            .unwrap_or_default();
        let mut badges = Vec::new();
        match mesh.mode {
            MeshMode::Sidecar => badges.push(Badge::Sidecar),
            MeshMode::Ambient => badges.push(Badge::Ambient),
            _ => {}
        }
        if mesh
            .waypoint
            .as_deref()
            .is_some_and(|value| !value.is_empty())
        {
            badges.push(Badge::Waypoint);
        }
        let id = self.intern(
            key,
            NodeRole::Container(ContainerKind::Namespace),
            namespace.to_string(),
            Some(self.cluster.clone()),
            Some(namespace.to_string()),
            Some(root),
            mesh,
            Health::NotApplicable,
            badges,
            false,
        );
        self.namespace_nodes.insert(namespace.to_string(), id);
        id
    }

    fn build_namespaces(&mut self, flows: &[FlowSample]) {
        let _root = self.intern_cluster();
        let mut names = BTreeSet::new();
        for workload in &self.inputs.workloads {
            if !is_system_namespace(&workload.namespace) {
                names.insert(workload.namespace.clone());
            }
        }
        for service in &self.inputs.services {
            if !is_system_namespace(&service.namespace) {
                names.insert(service.namespace.clone());
            }
        }
        for vs in &self.inputs.virtual_services {
            if !is_system_namespace(&vs.namespace) {
                names.insert(vs.namespace.clone());
            }
        }
        for flow in flows {
            if !is_system_namespace(&flow.source_namespace) {
                names.insert(flow.source_namespace.clone());
            }
            if !is_system_namespace(&flow.destination_namespace) {
                names.insert(flow.destination_namespace.clone());
            }
        }

        for info in &self.inputs.namespaces {
            let mode = namespace_mode(&info.labels);
            let revision = info
                .labels
                .get("istio.io/rev")
                .or_else(|| info.labels.get("istio-injection"))
                .cloned()
                .filter(|value| !value.is_empty());
            let waypoint = info.labels.get("istio.io/use-waypoint").cloned();
            self.namespace_mesh.insert(
                info.name.clone(),
                NodeMeshInfo {
                    mode,
                    revision,
                    waypoint,
                    sidecar_injected: mode == MeshMode::Sidecar,
                    ambient_enrolled: mode == MeshMode::Ambient,
                },
            );
        }

        for name in names {
            if !self.query.includes_namespace(&name) {
                continue;
            }
            if !self.query.include_control_plane && name == "istio-system" {
                continue;
            }
            let _ = self.ensure_namespace(&name);
        }
    }

    fn mesh_for_namespace(&self, namespace: &str) -> NodeMeshInfo {
        self.namespace_mesh
            .get(namespace)
            .cloned()
            .unwrap_or_default()
    }

    fn build_workload_nodes(&mut self) {
        let mut workloads = self.inputs.workloads.clone();
        workloads.sort_by(|a, b| {
            a.namespace
                .cmp(&b.namespace)
                .then_with(|| a.name.cmp(&b.name))
        });
        for info in workloads {
            if !self.query.includes_namespace(&info.namespace)
                || is_system_namespace(&info.namespace)
                || (!self.query.include_control_plane && info.namespace == "istio-system")
            {
                continue;
            }
            let ns_id = self.ensure_namespace(&info.namespace);
            let mesh = self.workload_mesh(&info);
            let health = workload_health(&info);
            let mut badges = Vec::new();
            if info.has_sidecar || mesh.mode == MeshMode::Sidecar {
                badges.push(Badge::Sidecar);
            }
            if mesh.mode == MeshMode::Ambient {
                badges.push(Badge::Ambient);
            }
            if info.is_waypoint {
                badges.push(Badge::Waypoint);
            }
            if info.is_gateway {
                badges.push(Badge::Gateway);
            }
            if info.desired > 0 {
                badges.push(Badge::PodCount(info.ready, info.desired));
            }
            let role = if info.is_waypoint {
                NodeRole::Entity(EntityKind::Waypoint)
            } else if info.is_gateway {
                NodeRole::Entity(EntityKind::Gateway(GatewayKind::Ingress))
            } else {
                NodeRole::Entity(EntityKind::Workload {
                    kind: info.kind.clone(),
                    ready: info.ready,
                    desired: info.desired,
                })
            };
            let key = NodeKey::Workload {
                cluster: self.cluster.clone(),
                namespace: info.namespace.clone(),
                name: info.name.clone(),
            };
            let id = self.intern(
                key,
                role,
                info.name.clone(),
                Some(self.cluster.clone()),
                Some(info.namespace.clone()),
                Some(ns_id),
                mesh,
                health,
                badges,
                info.namespace == "istio-system" && info.kind == "Control plane",
            );
            self.workload_nodes
                .insert((info.namespace.clone(), info.name.clone()), id);
        }
    }

    fn workload_mesh(&self, info: &WorkloadInfo) -> NodeMeshInfo {
        let mut mesh = self.mesh_for_namespace(&info.namespace);
        if let Some(mode) = info.mesh_mode {
            mesh.mode = mode;
            mesh.ambient_enrolled = mode == MeshMode::Ambient;
            mesh.sidecar_injected = mode == MeshMode::Sidecar;
        }
        if info.has_sidecar {
            mesh.mode = MeshMode::Sidecar;
            mesh.sidecar_injected = true;
        }
        mesh
    }

    fn build_service_nodes(&mut self) {
        let mut services = self.inputs.services.clone();
        services.sort_by(|a, b| {
            a.namespace
                .cmp(&b.namespace)
                .then_with(|| a.name.cmp(&b.name))
        });
        for info in services {
            if !self.query.includes_namespace(&info.namespace)
                || is_system_namespace(&info.namespace)
                || (info.namespace == "default" && info.name == "kubernetes")
            {
                continue;
            }
            let ns_id = self.ensure_namespace(&info.namespace);
            let key = NodeKey::Service {
                cluster: self.cluster.clone(),
                namespace: info.namespace.clone(),
                name: info.name.clone(),
            };
            let id = self.intern(
                key,
                NodeRole::Entity(EntityKind::Service {
                    cluster_ip: info.cluster_ip.clone(),
                    ports: info.ports.clone(),
                }),
                info.name.clone(),
                Some(self.cluster.clone()),
                Some(info.namespace.clone()),
                Some(ns_id),
                self.mesh_for_namespace(&info.namespace),
                Health::Healthy,
                Vec::new(),
                false,
            );
            self.service_nodes
                .insert((info.namespace.clone(), info.name.clone()), id);
        }
    }

    fn build_app_nodes(&mut self) {
        let mut apps = BTreeSet::new();
        for workload in &self.inputs.workloads {
            if let Some(app) = workload.labels.get("app")
                && !app.is_empty()
            {
                apps.insert((workload.namespace.clone(), app.clone()));
            }
        }
        for flow in aggregate(&self.inputs.telemetry) {
            let source_app = if flow.source_app.is_empty() {
                flow.source_workload.clone()
            } else {
                flow.source_app.clone()
            };
            let dest_app = if flow.destination_app.is_empty() {
                flow.destination_workload.clone()
            } else {
                flow.destination_app.clone()
            };
            apps.insert((flow.source_namespace.clone(), source_app));
            apps.insert((flow.destination_namespace.clone(), dest_app));
        }
        for (namespace, app) in apps {
            if !self.query.includes_namespace(&namespace) {
                continue;
            }
            let ns_id = self.ensure_namespace(&namespace);
            let key = NodeKey::App {
                cluster: self.cluster.clone(),
                namespace: namespace.clone(),
                app: app.clone(),
            };
            let id = self.intern(
                key,
                NodeRole::Entity(EntityKind::App),
                app.clone(),
                Some(self.cluster.clone()),
                Some(namespace.clone()),
                Some(ns_id),
                self.mesh_for_namespace(&namespace),
                Health::Healthy,
                Vec::new(),
                false,
            );
            self.app_nodes.insert((namespace, app), id);
        }
    }

    fn ensure_workload_node(&mut self, namespace: &str, name: &str) -> NodeId {
        let key_pair = (namespace.to_string(), name.to_string());
        if let Some(id) = self.workload_nodes.get(&key_pair) {
            return *id;
        }
        let ns_id = self.ensure_namespace(namespace);
        let mesh = self.mesh_for_namespace(namespace);
        let mut badges = Vec::new();
        match mesh.mode {
            MeshMode::Sidecar => badges.push(Badge::Sidecar),
            MeshMode::Ambient => badges.push(Badge::Ambient),
            _ => {}
        }
        let key = NodeKey::Workload {
            cluster: self.cluster.clone(),
            namespace: namespace.to_string(),
            name: name.to_string(),
        };
        let id = self.intern(
            key,
            NodeRole::Entity(EntityKind::Workload {
                kind: "Workload".to_string(),
                ready: 0,
                desired: 0,
            }),
            name.to_string(),
            Some(self.cluster.clone()),
            Some(namespace.to_string()),
            Some(ns_id),
            mesh,
            Health::Unknown,
            badges,
            false,
        );
        self.workload_nodes.insert(key_pair, id);
        id
    }

    fn ensure_service_node(&mut self, namespace: &str, name: &str) -> NodeId {
        let key_pair = (namespace.to_string(), name.to_string());
        if let Some(id) = self.service_nodes.get(&key_pair) {
            return *id;
        }
        let ns_id = self.ensure_namespace(namespace);
        let key = NodeKey::Service {
            cluster: self.cluster.clone(),
            namespace: namespace.to_string(),
            name: name.to_string(),
        };
        let id = self.intern(
            key,
            NodeRole::Entity(EntityKind::Service {
                cluster_ip: None,
                ports: Vec::new(),
            }),
            name.to_string(),
            Some(self.cluster.clone()),
            Some(namespace.to_string()),
            Some(ns_id),
            self.mesh_for_namespace(namespace),
            Health::Unknown,
            Vec::new(),
            false,
        );
        self.service_nodes.insert(key_pair, id);
        id
    }

    fn ensure_app_node(&mut self, namespace: &str, app: &str) -> NodeId {
        let key_pair = (namespace.to_string(), app.to_string());
        if let Some(id) = self.app_nodes.get(&key_pair) {
            return *id;
        }
        let ns_id = self.ensure_namespace(namespace);
        let key = NodeKey::App {
            cluster: self.cluster.clone(),
            namespace: namespace.to_string(),
            app: app.to_string(),
        };
        let id = self.intern(
            key,
            NodeRole::Entity(EntityKind::App),
            app.to_string(),
            Some(self.cluster.clone()),
            Some(namespace.to_string()),
            Some(ns_id),
            self.mesh_for_namespace(namespace),
            Health::Unknown,
            Vec::new(),
            false,
        );
        self.app_nodes.insert(key_pair, id);
        id
    }

    fn resolve_workload_name(&self, _namespace: &str, workload: &str) -> String {
        let workload = if workload.is_empty() {
            "unknown"
        } else {
            workload
        };
        workload.to_string()
    }

    fn service_for_workload(&self, namespace: &str, workload: &str) -> Option<String> {
        let workload_labels = self
            .inputs
            .workloads
            .iter()
            .find(|info| info.namespace == namespace && info.name == workload)
            .map(|info| &info.labels);
        let mut candidates = self
            .inputs
            .services
            .iter()
            .filter(|service| service.namespace == namespace)
            .collect::<Vec<_>>();
        candidates.sort_by(|a, b| a.name.cmp(&b.name));
        if let Some(labels) = workload_labels {
            for service in &candidates {
                if !service.selector.is_empty()
                    && service
                        .selector
                        .iter()
                        .all(|(key, value)| labels.get(key) == Some(value))
                {
                    return Some(service.name.clone());
                }
            }
        }
        candidates
            .iter()
            .find(|service| service.name == workload)
            .map(|service| service.name.clone())
    }

    fn endpoint_for_flow(&mut self, flow: &FlowSample, source: bool) -> Option<NodeId> {
        let namespace = if source {
            flow.source_namespace.as_str()
        } else {
            flow.destination_namespace.as_str()
        };
        if namespace.is_empty() {
            return None;
        }
        if !self.query.includes_namespace(namespace) || is_system_namespace(namespace) {
            return None;
        }
        if !self.query.include_control_plane && namespace == "istio-system" {
            return None;
        }
        let _ = self.ensure_namespace(namespace);
        let node = match self.query.detail_level {
            DetailLevel::Namespace => {
                let id = self.ensure_namespace(namespace);
                return Some(id);
            }
            DetailLevel::App => {
                let app = if source {
                    if flow.source_app.is_empty() {
                        flow.source_workload.as_str()
                    } else {
                        flow.source_app.as_str()
                    }
                } else if flow.destination_app.is_empty() {
                    flow.destination_workload.as_str()
                } else {
                    flow.destination_app.as_str()
                };
                let app = self.resolve_workload_name(namespace, app);
                self.ensure_app_node(namespace, &app)
            }
            DetailLevel::Service => {
                let service = if source {
                    self.service_for_workload(namespace, &flow.source_workload)
                        .unwrap_or_else(|| {
                            self.resolve_workload_name(namespace, &flow.source_workload)
                        })
                } else {
                    let service = service_short_name(&flow.destination_service);
                    if service.is_empty() {
                        self.service_for_workload(namespace, &flow.destination_workload)
                            .unwrap_or_else(|| {
                                self.resolve_workload_name(namespace, &flow.destination_workload)
                            })
                    } else {
                        service
                    }
                };
                self.ensure_service_node(namespace, &service)
            }
            DetailLevel::Workload => {
                let workload = if source {
                    self.resolve_workload_name(namespace, &flow.source_workload)
                } else {
                    self.resolve_workload_name(namespace, &flow.destination_workload)
                };
                self.ensure_workload_node(namespace, &workload)
            }
        };
        Some(node)
    }

    fn build_service_edges(&mut self) {
        let services = self.inputs.services.clone();
        for service in services {
            if service.selector.is_empty() {
                continue;
            }
            let Some(source) = self
                .service_nodes
                .get(&(service.namespace.clone(), service.name.clone()))
                .copied()
            else {
                continue;
            };
            for workload in &self.inputs.workloads {
                if workload.namespace != service.namespace {
                    continue;
                }
                if !service
                    .selector
                    .iter()
                    .all(|(key, value)| workload.labels.get(key) == Some(value))
                {
                    continue;
                }
                let Some(target) = self
                    .workload_nodes
                    .get(&(workload.namespace.clone(), workload.name.clone()))
                    .copied()
                else {
                    continue;
                };
                self.add_inferred_edge(source, target);
            }
        }
    }

    fn add_inferred_edge(&mut self, source: NodeId, target: NodeId) {
        if source == target || self.edge_map.contains_key(&(source, target)) {
            return;
        }
        let source_key = self.nodes[source.0 as usize].key.clone();
        let target_key = self.nodes[target.0 as usize].key.clone();
        let edge_id = EdgeId(self.edges.len() as u32);
        self.edges.push(GraphEdge {
            id: edge_id,
            source,
            target,
            protocols: Vec::new(),
            preferred_protocol: Protocol::Http,
            mtls: MtlsStatus::Unknown,
            health: Health::NotApplicable,
            origin: EdgeOrigin::InferredConfig,
            routes: Vec::new(),
            is_self_loop: false,
            aggregated_edges: 0,
            key: EdgeKey {
                source: source_key,
                target: target_key,
                protocol: None,
            },
        });
        self.edge_map.insert((source, target), edge_id);
    }

    fn build_traffic_edges(&mut self, flows: &[FlowSample]) {
        for flow in flows {
            if !flow.requests_per_sec.is_finite() || flow.requests_per_sec <= 0.0 {
                continue;
            }
            let Some(source) = self.endpoint_for_flow(flow, true) else {
                continue;
            };
            let Some(target) = self.endpoint_for_flow(flow, false) else {
                continue;
            };
            self.upsert_traffic_edge(source, target, flow);
        }
    }

    fn upsert_traffic_edge(&mut self, source: NodeId, target: NodeId, flow: &FlowSample) {
        let telemetry = ProtocolTelemetry {
            protocol: flow.protocol,
            requests_per_sec: flow.requests_per_sec,
            errors_per_sec: flow.errors_per_sec,
            error_ratio: flow.error_ratio(),
            latency_p50_ms: flow.latency_p50_ms,
            latency_p95_ms: flow.latency_p95_ms,
            latency_p99_ms: flow.latency_p99_ms,
            sent_bytes_per_sec: None,
            received_bytes_per_sec: None,
            responses: flow.responses.clone(),
        };
        if let Some(edge_id) = self.edge_map.get(&(source, target)).copied() {
            let edge = &mut self.edges[edge_id.0 as usize];
            edge.aggregated_edges += 1;
            if let Some(existing) = edge
                .protocols
                .iter_mut()
                .find(|item| item.protocol == flow.protocol)
            {
                existing.requests_per_sec += telemetry.requests_per_sec;
                existing.errors_per_sec += telemetry.errors_per_sec;
                existing.error_ratio =
                    (existing.errors_per_sec / existing.requests_per_sec).clamp(0.0, 1.0);
                existing.latency_p50_ms =
                    max_option(existing.latency_p50_ms, telemetry.latency_p50_ms);
                existing.latency_p95_ms =
                    max_option(existing.latency_p95_ms, telemetry.latency_p95_ms);
                existing.latency_p99_ms =
                    max_option(existing.latency_p99_ms, telemetry.latency_p99_ms);
                for (class, value) in &telemetry.responses {
                    *existing.responses.entry(*class).or_default() += *value;
                }
            } else {
                edge.protocols.push(telemetry);
            }
            edge.preferred_protocol = edge
                .protocols
                .iter()
                .max_by(|a, b| a.weight().total_cmp(&b.weight()))
                .map(|protocol| protocol.protocol)
                .unwrap_or(flow.protocol);
            edge.mtls = merge_mtls(edge.mtls, mtls_from_flow(flow));
            edge.health = edge_health(edge.error_ratio());
            return;
        }

        let source_key = self.nodes[source.0 as usize].key.clone();
        let target_key = self.nodes[target.0 as usize].key.clone();
        let edge_id = EdgeId(self.edges.len() as u32);
        let mtls = mtls_from_flow(flow);
        let error_ratio = flow.error_ratio();
        let edge = GraphEdge {
            id: edge_id,
            source,
            target,
            protocols: vec![telemetry],
            preferred_protocol: flow.protocol,
            mtls,
            health: edge_health(error_ratio),
            origin: EdgeOrigin::ObservedMetrics,
            routes: Vec::new(),
            is_self_loop: source == target,
            aggregated_edges: 1,
            key: EdgeKey {
                source: source_key,
                target: target_key,
                protocol: Some(flow.protocol),
            },
        };
        self.edges.push(edge);
        self.edge_map.insert((source, target), edge_id);
    }

    fn apply_virtual_services(&mut self) {
        let destination_rules = self.inputs.destination_rules.clone();
        let virtual_services = self.inputs.virtual_services.clone();
        let mut target_badges: BTreeMap<NodeId, Vec<Badge>> = BTreeMap::new();

        for vs in virtual_services {
            if !self.query.includes_namespace(&vs.namespace) {
                continue;
            }
            let vs_ref = ResourceRef {
                kind: "VirtualService".to_string(),
                namespace: vs.namespace.clone(),
                name: vs.name.clone(),
            };
            for route in &vs.routes {
                let total_weight: u32 = route
                    .destinations
                    .iter()
                    .filter_map(|destination| destination.weight)
                    .sum();
                let multiple = route.destinations.len() > 1;
                for destination in &route.destinations {
                    let (dest_namespace, dest_service) =
                        normalize_host(&destination.host, &vs.namespace);
                    let rule = destination_rules.iter().find(|rule| {
                        let (rule_ns, rule_service) = normalize_host(&rule.host, &rule.namespace);
                        rule_ns == dest_namespace && rule_service == dest_service
                    });
                    let weight_percent = if let Some(weight) = destination.weight {
                        if total_weight > 0 {
                            Some(weight as f32 / total_weight as f32 * 100.0)
                        } else {
                            None
                        }
                    } else if multiple {
                        Some(100.0 / route.destinations.len() as f32)
                    } else {
                        None
                    };
                    let split = RouteSplit {
                        virtual_service: Some(vs_ref.clone()),
                        destination_rule: rule.map(|rule| ResourceRef {
                            kind: "DestinationRule".to_string(),
                            namespace: rule.namespace.clone(),
                            name: rule.name.clone(),
                        }),
                        host: destination.host.clone(),
                        subset: destination.subset.clone(),
                        port: destination.port,
                        weight_percent,
                        matched: if route.matched.is_empty() {
                            None
                        } else {
                            Some(route.matched.join(", "))
                        },
                        is_config_only: false,
                    };
                    let targets = self.route_targets(
                        &dest_namespace,
                        &dest_service,
                        destination.subset.as_deref(),
                        rule,
                    );
                    let mut attached = false;
                    for target in &targets {
                        target_badges
                            .entry(*target)
                            .or_default()
                            .push(Badge::VirtualService);
                        if multiple {
                            target_badges
                                .entry(*target)
                                .or_default()
                                .push(Badge::TrafficShift);
                        }
                        if rule.is_some_and(|rule| {
                            rule.tls_mode
                                .as_deref()
                                .is_some_and(|mode| mode.eq_ignore_ascii_case("ISTIO_MUTUAL"))
                        }) {
                            target_badges.entry(*target).or_default().push(Badge::Mtls);
                        }
                        for edge in &mut self.edges {
                            if edge.target == *target
                                && edge.protocols.iter().any(|protocol| {
                                    matches!(protocol.protocol, Protocol::Http | Protocol::Grpc)
                                })
                            {
                                if !edge.routes.iter().any(|existing| {
                                    existing.host == split.host
                                        && existing.subset == split.subset
                                        && existing.virtual_service == split.virtual_service
                                }) {
                                    edge.routes.push(split.clone());
                                }
                                edge.origin = EdgeOrigin::Both;
                                attached = true;
                            }
                        }
                    }
                    let _ = attached;
                }
            }
        }

        for (node_id, badges) in target_badges {
            if let Some(node) = self.nodes.get_mut(node_id.0 as usize) {
                for badge in badges {
                    if !node.badges.contains(&badge) {
                        node.badges.push(badge);
                    }
                }
            }
        }
        for node in &mut self.nodes {
            if matches!(node.key, NodeKey::Cluster { .. }) {
                continue;
            }
            if node.badges.contains(&Badge::VirtualService) {
                node.badges.sort();
                node.badges.dedup();
            }
        }
    }

    fn route_targets(
        &self,
        namespace: &str,
        service: &str,
        subset: Option<&str>,
        rule: Option<&DestinationRuleInfo>,
    ) -> Vec<NodeId> {
        let mut targets = Vec::new();
        match self.query.detail_level {
            DetailLevel::Namespace => {
                if let Some(id) = self.namespace_nodes.get(namespace) {
                    targets.push(*id);
                }
            }
            DetailLevel::Service => {
                if let Some(id) = self
                    .service_nodes
                    .get(&(namespace.to_string(), service.to_string()))
                {
                    targets.push(*id);
                }
            }
            DetailLevel::App => {
                if let Some(id) = self
                    .app_nodes
                    .get(&(namespace.to_string(), service.to_string()))
                {
                    targets.push(*id);
                } else {
                    for ((ns, app), id) in &self.app_nodes {
                        if ns == namespace && app.starts_with(service) {
                            targets.push(*id);
                        }
                    }
                }
            }
            DetailLevel::Workload => {
                let subset_labels = subset.and_then(|subset_name| {
                    rule.and_then(|rule| {
                        rule.subsets
                            .iter()
                            .find(|item| item.name == subset_name)
                            .map(|item| &item.labels)
                    })
                });
                let selector = self
                    .inputs
                    .services
                    .iter()
                    .find(|item| item.namespace == namespace && item.name == service)
                    .map(|item| &item.selector);
                for info in &self.inputs.workloads {
                    if info.namespace != namespace {
                        continue;
                    }
                    let Some(id) = self
                        .workload_nodes
                        .get(&(namespace.to_string(), info.name.clone()))
                    else {
                        continue;
                    };
                    let matches = if let Some(labels) = subset_labels {
                        labels
                            .iter()
                            .all(|(key, value)| info.labels.get(key) == Some(value))
                    } else if let Some(selector) = selector.filter(|selector| !selector.is_empty())
                    {
                        selector
                            .iter()
                            .all(|(key, value)| info.labels.get(key) == Some(value))
                    } else {
                        info.name == service
                            || info.labels.get("app").is_some_and(|app| app == service)
                    };
                    if matches {
                        targets.push(*id);
                    }
                }
            }
        }
        targets.sort();
        targets.dedup();
        targets
    }

    fn finish(mut self) -> GraphSnapshot {
        if self.query.detail_level != DetailLevel::Namespace {
            let incident = self
                .edges
                .iter()
                .flat_map(|edge| [edge.source, edge.target])
                .collect::<BTreeSet<_>>();
            let remove = self
                .nodes
                .iter()
                .filter(|node| {
                    matches!(node.role, NodeRole::Container(ContainerKind::Namespace))
                        && node.children.is_empty()
                        && !incident.contains(&node.id)
                })
                .map(|node| node.id)
                .collect::<BTreeSet<_>>();
            if !remove.is_empty() {
                let mut remap = BTreeMap::new();
                let mut next = 0u32;
                for node in &self.nodes {
                    if !remove.contains(&node.id) {
                        remap.insert(node.id, NodeId(next));
                        next += 1;
                    }
                }
                self.root = self.root.and_then(|id| remap.get(&id).copied());
                let mut retained = Vec::with_capacity(self.nodes.len() - remove.len());
                for mut node in self.nodes.drain(..) {
                    if remove.contains(&node.id) {
                        continue;
                    }
                    node.id = remap[&node.id];
                    node.parent = node.parent.and_then(|parent| remap.get(&parent).copied());
                    node.children = node
                        .children
                        .iter()
                        .filter_map(|child| remap.get(child).copied())
                        .collect();
                    retained.push(node);
                }
                self.nodes = retained;
                for edge in &mut self.edges {
                    edge.source = remap[&edge.source];
                    edge.target = remap[&edge.target];
                }
            }
        }

        self.edges.sort_by(|a, b| {
            a.source
                .cmp(&b.source)
                .then_with(|| a.target.cmp(&b.target))
        });
        for (index, edge) in self.edges.iter_mut().enumerate() {
            edge.id = EdgeId(index as u32);
        }
        self.edge_map.clear();
        for edge in &self.edges {
            self.edge_map.insert((edge.source, edge.target), edge.id);
        }

        let roots = self.root.into_iter().collect::<Vec<_>>();
        let mut snapshot = GraphSnapshot {
            generation: 0,
            structure_hash: 0,
            roots,
            nodes: self.nodes,
            edges: self.edges,
            query: self.query.clone(),
            warnings: Vec::new(),
        };
        snapshot.structure_hash = structure_hash(&snapshot);
        snapshot
    }
}

fn merge_mtls(current: MtlsStatus, next: MtlsStatus) -> MtlsStatus {
    match (current, next) {
        (MtlsStatus::MutualTls, MtlsStatus::MutualTls) => MtlsStatus::MutualTls,
        (MtlsStatus::Plaintext, MtlsStatus::Plaintext) => MtlsStatus::Plaintext,
        (MtlsStatus::Unknown, other) | (other, MtlsStatus::Unknown) => other,
        (MtlsStatus::MutualTls, MtlsStatus::Plaintext)
        | (MtlsStatus::Plaintext, MtlsStatus::MutualTls)
        | (MtlsStatus::MutualTls, MtlsStatus::Partial { .. })
        | (MtlsStatus::Plaintext, MtlsStatus::Partial { .. })
        | (MtlsStatus::Partial { .. }, MtlsStatus::MutualTls)
        | (MtlsStatus::Partial { .. }, MtlsStatus::Plaintext) => {
            MtlsStatus::Partial { mtls_ratio: 0.5 }
        }
        (MtlsStatus::Partial { mtls_ratio: a }, MtlsStatus::Partial { mtls_ratio: b }) => {
            MtlsStatus::Partial {
                mtls_ratio: ((a + b) / 2.0).clamp(0.0, 1.0),
            }
        }
    }
}

fn mtls_from_flow(flow: &FlowSample) -> MtlsStatus {
    match flow.mtls_ratio() {
        Some(ratio) if ratio >= 0.999 => MtlsStatus::MutualTls,
        Some(ratio) if ratio <= 0.001 => MtlsStatus::Plaintext,
        Some(ratio) => MtlsStatus::Partial { mtls_ratio: ratio },
        None => MtlsStatus::Unknown,
    }
}

fn edge_health(error_ratio: f64) -> Health {
    if error_ratio >= 0.05 {
        Health::Failure
    } else if error_ratio > 0.0 {
        Health::Degraded
    } else {
        Health::Healthy
    }
}

fn max_option(current: Option<f64>, next: Option<f64>) -> Option<f64> {
    match (current, next) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn workload_health(info: &WorkloadInfo) -> Health {
    if info.desired == 0 {
        return Health::Healthy;
    }
    if info.ready >= info.desired {
        Health::Healthy
    } else if info.ready == 0 {
        Health::Failure
    } else {
        Health::Degraded
    }
}

fn is_system_namespace(namespace: &str) -> bool {
    matches!(
        namespace,
        "kube-system" | "kube-public" | "kube-node-lease" | "local-path-storage"
    )
}

pub fn namespace_mode(labels: &BTreeMap<String, String>) -> MeshMode {
    if labels
        .get("istio.io/dataplane-mode")
        .is_some_and(|value| value == "ambient")
    {
        MeshMode::Ambient
    } else if labels
        .get("istio-injection")
        .is_some_and(|value| value == "enabled")
        || labels.contains_key("istio.io/rev")
    {
        MeshMode::Sidecar
    } else {
        MeshMode::Unenrolled
    }
}

pub fn normalize_host(host: &str, default_namespace: &str) -> (String, String) {
    let host = host.trim().trim_end_matches('.');
    if host == "*" || host.is_empty() {
        return (default_namespace.to_string(), host.to_string());
    }
    let parts = host.split('.').collect::<Vec<_>>();
    match parts.as_slice() {
        [name] => (default_namespace.to_string(), (*name).to_string()),
        [name, namespace, ..] => ((*namespace).to_string(), (*name).to_string()),
        [] => (default_namespace.to_string(), String::new()),
    }
}

fn structure_hash(snapshot: &GraphSnapshot) -> u64 {
    let mut hasher = DefaultHasher::new();
    snapshot.query.detail_level.hash(&mut hasher);
    for node in &snapshot.nodes {
        node.key.hash(&mut hasher);
        node.parent.hash(&mut hasher);
    }
    for edge in &snapshot.edges {
        edge.key.source.hash(&mut hasher);
        edge.key.target.hash(&mut hasher);
    }
    hasher.finish()
}

pub fn mock_inputs() -> GraphInputs {
    let namespace = |name: &str, labels: &[(&str, &str)]| NamespaceInfo {
        name: name.to_string(),
        labels: labels
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect(),
    };
    let labels = |items: &[(&str, &str)]| -> BTreeMap<String, String> {
        items
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    };
    let workload = |namespace: &str,
                    name: &str,
                    app: &str,
                    version: &str,
                    ready: u32,
                    desired: u32,
                    sidecar: bool| WorkloadInfo {
        namespace: namespace.to_string(),
        name: name.to_string(),
        kind: "Deployment".to_string(),
        ready,
        desired,
        labels: labels(&[("app", app), ("version", version)]),
        mesh_mode: None,
        has_sidecar: sidecar,
        is_waypoint: false,
        is_gateway: false,
    };
    let service = |namespace: &str, name: &str, app: &str| ServiceInfo {
        namespace: namespace.to_string(),
        name: name.to_string(),
        cluster_ip: Some("10.96.0.10".to_string()),
        ports: vec![9080],
        selector: labels(&[("app", app)]),
    };
    let metric_row = |pairs: &[(&str, &str)], value: f64| super::telemetry::MetricRow {
        labels: labels(pairs),
        value,
    };

    let http_row = |source_ns: &str,
                    source_workload: &str,
                    source_app: &str,
                    dest_ns: &str,
                    dest_workload: &str,
                    dest_service: &str,
                    dest_app: &str,
                    code: &str,
                    rate: f64| {
        metric_row(
            &[
                ("source_workload_namespace", source_ns),
                ("source_workload", source_workload),
                ("source_app", source_app),
                ("destination_workload_namespace", dest_ns),
                ("destination_workload", dest_workload),
                ("destination_service", dest_service),
                ("destination_app", dest_app),
                ("request_protocol", "http"),
                ("response_code", code),
                ("connection_security_policy", "mutual_tls"),
            ],
            rate,
        )
    };

    GraphInputs {
        cluster_name: "demo-cluster".to_string(),
        namespaces: vec![
            namespace("client", &[("istio-injection", "enabled")]),
            namespace("bookinfo", &[("istio-injection", "enabled")]),
            namespace("payments", &[("istio.io/dataplane-mode", "ambient")]),
        ],
        workloads: vec![
            workload("client", "loadgenerator", "loadgenerator", "v1", 1, 1, true),
            workload(
                "bookinfo",
                "productpage-v1",
                "productpage",
                "v1",
                1,
                1,
                true,
            ),
            workload("bookinfo", "details-v1", "details", "v1", 1, 1, true),
            workload("bookinfo", "reviews-v1", "reviews", "v1", 1, 1, true),
            workload("bookinfo", "reviews-v2", "reviews", "v2", 1, 1, true),
            workload("payments", "payments", "payments", "v1", 2, 2, false),
        ],
        services: vec![
            service("bookinfo", "productpage", "productpage"),
            service("bookinfo", "details", "details"),
            service("bookinfo", "reviews", "reviews"),
            service("payments", "payments", "payments"),
        ],
        virtual_services: vec![VirtualServiceInfo {
            namespace: "bookinfo".to_string(),
            name: "reviews".to_string(),
            hosts: vec!["reviews".to_string()],
            gateways: vec!["mesh".to_string()],
            routes: vec![VirtualRouteInfo {
                matched: vec!["uri prefix /reviews".to_string()],
                destinations: vec![
                    VirtualDestinationInfo {
                        host: "reviews".to_string(),
                        subset: Some("v1".to_string()),
                        port: Some(9080),
                        weight: Some(80),
                    },
                    VirtualDestinationInfo {
                        host: "reviews".to_string(),
                        subset: Some("v2".to_string()),
                        port: Some(9080),
                        weight: Some(20),
                    },
                ],
            }],
        }],
        destination_rules: vec![DestinationRuleInfo {
            namespace: "bookinfo".to_string(),
            name: "reviews".to_string(),
            host: "reviews".to_string(),
            subsets: vec![
                SubsetInfo {
                    name: "v1".to_string(),
                    labels: labels(&[("version", "v1")]),
                },
                SubsetInfo {
                    name: "v2".to_string(),
                    labels: labels(&[("version", "v2")]),
                },
            ],
            tls_mode: Some("ISTIO_MUTUAL".to_string()),
        }],
        telemetry: RawTelemetry {
            http: vec![
                http_row(
                    "client",
                    "loadgenerator",
                    "loadgenerator",
                    "bookinfo",
                    "productpage-v1",
                    "productpage.bookinfo.svc.cluster.local",
                    "productpage",
                    "200",
                    42.0,
                ),
                http_row(
                    "bookinfo",
                    "productpage-v1",
                    "productpage",
                    "bookinfo",
                    "details-v1",
                    "details.bookinfo.svc.cluster.local",
                    "details",
                    "200",
                    30.0,
                ),
                http_row(
                    "bookinfo",
                    "productpage-v1",
                    "productpage",
                    "bookinfo",
                    "reviews-v1",
                    "reviews.bookinfo.svc.cluster.local",
                    "reviews",
                    "200",
                    24.0,
                ),
                http_row(
                    "bookinfo",
                    "productpage-v1",
                    "productpage",
                    "bookinfo",
                    "reviews-v2",
                    "reviews.bookinfo.svc.cluster.local",
                    "reviews",
                    "500",
                    6.0,
                ),
                http_row(
                    "bookinfo",
                    "reviews-v1",
                    "reviews",
                    "payments",
                    "payments",
                    "payments.payments.svc.cluster.local",
                    "payments",
                    "200",
                    18.0,
                ),
                http_row(
                    "bookinfo",
                    "reviews-v2",
                    "reviews",
                    "payments",
                    "payments",
                    "payments.payments.svc.cluster.local",
                    "payments",
                    "200",
                    4.0,
                ),
            ],
            tcp: vec![metric_row(
                &[
                    ("source_workload_namespace", "bookinfo"),
                    ("source_workload", "reviews-v2"),
                    ("destination_workload_namespace", "payments"),
                    ("destination_workload", "payments"),
                    ("connection_security_policy", "mutual_tls"),
                ],
                2.2,
            )],
            latency: vec![metric_row(
                &[
                    ("source_workload_namespace", "bookinfo"),
                    ("source_workload", "productpage-v1"),
                    ("destination_workload_namespace", "bookinfo"),
                    ("destination_workload", "reviews-v1"),
                    ("quantile", "0.95"),
                ],
                82.0,
            )],
            window: "2m".to_string(),
        },
    }
}

pub fn mock_snapshot(detail_level: DetailLevel) -> GraphSnapshot {
    build_graph(
        &mock_inputs(),
        &GraphQuery {
            detail_level,
            ..GraphQuery::default()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::telemetry::parse_service_namespace;

    #[test]
    fn mock_workload_graph_has_compound_hierarchy_and_edges() {
        let snapshot = mock_snapshot(DetailLevel::Workload);
        assert_eq!(snapshot.nodes.len(), 1 + 3 + 6 + 4);
        assert!(
            snapshot
                .edges
                .iter()
                .any(|edge| matches!(edge.origin, EdgeOrigin::InferredConfig)),
            "selector-derived config edges should keep the graph connected without metrics"
        );
        assert_eq!(snapshot.roots.len(), 1);
        let cluster = snapshot.node(snapshot.roots[0]).unwrap();
        assert_eq!(cluster.children.len(), 3);
        for edge in &snapshot.edges {
            assert!(snapshot.node(edge.source).is_some());
            assert!(snapshot.node(edge.target).is_some());
        }

        let reviews_v1 = snapshot
            .nodes
            .iter()
            .find(|node| node.label == "reviews-v1")
            .unwrap();
        let reviews_v2 = snapshot
            .nodes
            .iter()
            .find(|node| node.label == "reviews-v2")
            .unwrap();
        let edge_v1 = snapshot
            .edges
            .iter()
            .find(|edge| edge.target == reviews_v1.id)
            .unwrap();
        let edge_v2 = snapshot
            .edges
            .iter()
            .find(|edge| edge.target == reviews_v2.id)
            .unwrap();
        assert_eq!(edge_v1.routes.len(), 1);
        assert_eq!(edge_v1.routes[0].weight_percent, Some(80.0));
        assert_eq!(edge_v2.routes[0].weight_percent, Some(20.0));
        assert!(reviews_v1.badges.contains(&Badge::TrafficShift));
        assert_eq!(edge_v2.error_ratio(), 1.0);
        assert_eq!(edge_v2.health, Health::Failure);
        assert!(matches!(
            snapshot.nodes[0].role,
            NodeRole::Container(ContainerKind::Cluster)
        ));
    }

    #[test]
    fn drops_empty_namespace_containers_without_breaking_ids() {
        let mut inputs = mock_inputs();
        inputs.namespaces.push(NamespaceInfo {
            name: "empty".to_string(),
            labels: BTreeMap::new(),
        });
        let snapshot = build_graph(
            &inputs,
            &GraphQuery {
                detail_level: DetailLevel::Workload,
                ..GraphQuery::default()
            },
        );
        assert!(snapshot.nodes.iter().all(|node| node.label != "empty"));
        for (index, node) in snapshot.nodes.iter().enumerate() {
            assert_eq!(node.id.0 as usize, index);
            if let Some(parent) = node.parent {
                assert!(snapshot.node(parent).is_some());
            }
            for child in &node.children {
                assert!(snapshot.node(*child).is_some());
            }
        }
        for edge in &snapshot.edges {
            assert!(snapshot.node(edge.source).is_some());
            assert!(snapshot.node(edge.target).is_some());
        }
    }

    #[test]
    fn mock_namespace_graph_aggregates_flows() {
        let snapshot = mock_snapshot(DetailLevel::Namespace);
        let namespaces = snapshot
            .nodes
            .iter()
            .filter(|node| matches!(node.role, NodeRole::Container(ContainerKind::Namespace)))
            .count();
        assert_eq!(namespaces, 3);
        assert!(!snapshot.edges.is_empty());
        for edge in &snapshot.edges {
            assert!(matches!(
                snapshot.node(edge.source).unwrap().role,
                NodeRole::Container(ContainerKind::Namespace)
            ));
        }
    }

    #[test]
    fn mock_service_and_app_levels_build_edges() {
        for level in [DetailLevel::Service, DetailLevel::App] {
            let snapshot = mock_snapshot(level);
            assert!(!snapshot.edges.is_empty(), "level {level:?} has no edges");
            let leaves = snapshot
                .nodes
                .iter()
                .filter(|node| !node.role.is_container())
                .count();
            assert!(leaves > 0, "level {level:?} has no entities");
        }
    }

    #[test]
    fn normalizes_istio_hosts() {
        assert_eq!(
            normalize_host("reviews.bookinfo.svc.cluster.local", "default"),
            ("bookinfo".to_string(), "reviews".to_string())
        );
        assert_eq!(
            normalize_host("reviews", "bookinfo"),
            ("bookinfo".to_string(), "reviews".to_string())
        );
        assert_eq!(
            normalize_host("reviews.payments", "bookinfo"),
            ("payments".to_string(), "reviews".to_string())
        );
    }

    #[test]
    fn telemetry_helpers_parse_service_names() {
        assert_eq!(
            service_short_name("reviews.bookinfo.svc.cluster.local"),
            "reviews"
        );
        assert_eq!(
            parse_service_namespace("reviews.bookinfo.svc.cluster.local"),
            "bookinfo"
        );
    }
}
