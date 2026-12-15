#![allow(dead_code)]
//! Pure graph domain model for the Istio topology view.

use std::collections::BTreeMap;

use super::geometry::{Rect, Vec2};

#[derive(Copy, Clone, Eq, PartialEq, Hash, Ord, PartialOrd, Debug, Default)]
pub struct NodeId(pub u32);

#[derive(Copy, Clone, Eq, PartialEq, Hash, Ord, PartialOrd, Debug, Default)]
pub struct EdgeId(pub u32);

#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum NodeKey {
    Cluster {
        cluster: String,
    },
    Namespace {
        cluster: String,
        namespace: String,
    },
    App {
        cluster: String,
        namespace: String,
        app: String,
    },
    Service {
        cluster: String,
        namespace: String,
        name: String,
    },
    Workload {
        cluster: String,
        namespace: String,
        name: String,
    },
    Pod {
        cluster: String,
        namespace: String,
        name: String,
    },
    Gateway {
        cluster: String,
        namespace: String,
        kind: GatewayKind,
        name: String,
    },
    Waypoint {
        cluster: String,
        namespace: String,
        name: String,
    },
    ServiceEntry {
        cluster: String,
        namespace: String,
        name: String,
    },
    ControlPlane {
        cluster: String,
        name: String,
    },
    External {
        cluster: String,
        host: String,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum MeshMode {
    Sidecar,
    Ambient,
    Unenrolled,
    Unknown,
}

impl MeshMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Sidecar => "Sidecar",
            Self::Ambient => "Ambient",
            Self::Unenrolled => "No mesh",
            Self::Unknown => "Unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum Health {
    Healthy,
    Degraded,
    Failure,
    Unknown,
    NotApplicable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum GatewayKind {
    Ingress,
    Egress,
    Waypoint,
}

impl GatewayKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ingress => "Ingress gateway",
            Self::Egress => "Egress gateway",
            Self::Waypoint => "Waypoint",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum ContainerKind {
    Cluster,
    Namespace,
    AppGroup,
}

#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum EntityKind {
    App,
    Service {
        cluster_ip: Option<String>,
        ports: Vec<u16>,
    },
    Workload {
        kind: String,
        ready: u32,
        desired: u32,
    },
    Pod {
        node: Option<String>,
        phase: String,
    },
    Gateway(GatewayKind),
    Waypoint,
    ServiceEntry {
        hosts: Vec<String>,
    },
    ControlPlane {
        version: String,
    },
    External,
    Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum NodeRole {
    Container(ContainerKind),
    Entity(EntityKind),
}

impl NodeRole {
    pub fn is_container(&self) -> bool {
        matches!(self, Self::Container(_))
    }
}

#[derive(Clone, Debug, Default)]
pub struct NodeMeshInfo {
    pub mode: MeshMode,
    pub revision: Option<String>,
    pub waypoint: Option<String>,
    pub sidecar_injected: bool,
    pub ambient_enrolled: bool,
}

/// Placeholder default for `MeshMode` in derived `Default` contexts.
impl Default for MeshMode {
    fn default() -> Self {
        Self::Unknown
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum Badge {
    Sidecar,
    Ambient,
    Waypoint,
    Gateway,
    VirtualService,
    TrafficShift,
    FaultInjection,
    Mirroring,
    Mtls,
    Plaintext,
    External,
    Misconfigured,
    Idle,
    PodCount(u32, u32),
}

#[derive(Clone, Debug)]
pub struct GraphNode {
    pub id: NodeId,
    pub key: NodeKey,
    pub role: NodeRole,
    pub label: String,
    pub cluster: Option<String>,
    pub namespace: Option<String>,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub mesh: NodeMeshInfo,
    pub health: Health,
    pub badges: Vec<Badge>,
    pub is_control_plane: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum Protocol {
    #[default]
    Http,
    Grpc,
    Tcp,
}

impl Protocol {
    pub fn label(self) -> &'static str {
        match self {
            Self::Http => "HTTP",
            Self::Grpc => "gRPC",
            Self::Tcp => "TCP",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum ResponseClass {
    Success2xx,
    Redirect3xx,
    Client4xx,
    Server5xx,
    GrpcError,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MtlsStatus {
    MutualTls,
    Plaintext,
    Partial { mtls_ratio: f32 },
    Unknown,
}

impl MtlsStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::MutualTls => "mTLS",
            Self::Plaintext => "plaintext",
            Self::Partial { .. } => "partial mTLS",
            Self::Unknown => "TLS unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProtocolTelemetry {
    pub protocol: Protocol,
    /// HTTP/gRPC requests per second, or TCP connections per second.
    pub requests_per_sec: f64,
    pub errors_per_sec: f64,
    pub error_ratio: f64,
    pub latency_p50_ms: Option<f64>,
    pub latency_p95_ms: Option<f64>,
    pub latency_p99_ms: Option<f64>,
    pub sent_bytes_per_sec: Option<f64>,
    pub received_bytes_per_sec: Option<f64>,
    pub responses: BTreeMap<ResponseClass, f64>,
}

impl ProtocolTelemetry {
    pub fn weight(&self) -> f64 {
        self.requests_per_sec
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct ResourceRef {
    pub kind: String,
    pub namespace: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RouteSplit {
    pub virtual_service: Option<ResourceRef>,
    pub destination_rule: Option<ResourceRef>,
    pub host: String,
    pub subset: Option<String>,
    pub port: Option<u16>,
    pub weight_percent: Option<f32>,
    pub matched: Option<String>,
    pub is_config_only: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum EdgeOrigin {
    ObservedMetrics,
    InferredConfig,
    Both,
}

#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct EdgeKey {
    pub source: NodeKey,
    pub target: NodeKey,
    pub protocol: Option<Protocol>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GraphEdge {
    pub id: EdgeId,
    pub source: NodeId,
    pub target: NodeId,
    pub protocols: Vec<ProtocolTelemetry>,
    pub preferred_protocol: Protocol,
    pub mtls: MtlsStatus,
    pub health: Health,
    pub origin: EdgeOrigin,
    pub routes: Vec<RouteSplit>,
    pub is_self_loop: bool,
    pub aggregated_edges: usize,
    pub key: EdgeKey,
}

impl GraphEdge {
    pub fn weight(&self) -> f64 {
        self.protocols
            .iter()
            .map(ProtocolTelemetry::weight)
            .fold(0.0, f64::max)
    }

    pub fn total_rate(&self) -> f64 {
        self.protocols
            .iter()
            .map(ProtocolTelemetry::weight)
            .sum::<f64>()
    }

    pub fn error_ratio(&self) -> f64 {
        let requests = self
            .protocols
            .iter()
            .map(|protocol| protocol.requests_per_sec)
            .sum::<f64>();
        if requests <= 0.0 {
            return 0.0;
        }
        let errors = self
            .protocols
            .iter()
            .map(|protocol| protocol.errors_per_sec)
            .sum::<f64>();
        (errors / requests).clamp(0.0, 1.0)
    }

    pub fn latency_p95_ms(&self) -> Option<f64> {
        self.protocols
            .iter()
            .filter_map(|protocol| protocol.latency_p95_ms)
            .fold(None, |current, value| {
                Some(current.map_or(value, |current: f64| current.max(value)))
            })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Default)]
pub enum DetailLevel {
    Namespace,
    App,
    Service,
    #[default]
    Workload,
}

impl DetailLevel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Namespace => "Namespaces",
            Self::App => "Apps",
            Self::Service => "Services",
            Self::Workload => "Workloads",
        }
    }
}

#[derive(Clone, Debug)]
pub struct GraphQuery {
    pub detail_level: DetailLevel,
    pub namespace_scope: Vec<String>,
    pub include_control_plane: bool,
    pub include_unobserved: bool,
    pub window: String,
}

impl Default for GraphQuery {
    fn default() -> Self {
        Self {
            detail_level: DetailLevel::Workload,
            namespace_scope: Vec::new(),
            include_control_plane: true,
            include_unobserved: false,
            window: "2m".to_string(),
        }
    }
}

impl GraphQuery {
    pub fn includes_namespace(&self, namespace: &str) -> bool {
        self.namespace_scope.is_empty()
            || self
                .namespace_scope
                .iter()
                .any(|candidate| candidate == namespace)
    }
}

#[derive(Clone, Debug, Default)]
pub struct GraphSnapshot {
    pub generation: u64,
    pub structure_hash: u64,
    pub roots: Vec<NodeId>,
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    pub query: GraphQuery,
    pub warnings: Vec<String>,
}

impl GraphSnapshot {
    pub fn node(&self, id: NodeId) -> Option<&GraphNode> {
        self.nodes.get(id.0 as usize)
    }

    pub fn edge(&self, id: EdgeId) -> Option<&GraphEdge> {
        self.edges.get(id.0 as usize)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum EdgeRoute {
    Cubic {
        start: Vec2,
        control_a: Vec2,
        control_b: Vec2,
        end: Vec2,
    },
    Polyline {
        points: Vec<Vec2>,
    },
}

impl Default for EdgeRoute {
    fn default() -> Self {
        Self::Polyline { points: Vec::new() }
    }
}

impl EdgeRoute {
    pub fn end(&self) -> Vec2 {
        match self {
            Self::Cubic { end, .. } => *end,
            Self::Polyline { points } => points.last().copied().unwrap_or_default(),
        }
    }

    pub fn point_at(&self, t: f32) -> Vec2 {
        match self {
            Self::Cubic {
                start,
                control_a,
                control_b,
                end,
            } => {
                let one = 1.0 - t;
                let a = one * one * one;
                let b = 3.0 * one * one * t;
                let c = 3.0 * one * t * t;
                let d = t * t * t;
                Vec2::new(
                    start.x * a + control_a.x * b + control_b.x * c + end.x * d,
                    start.y * a + control_a.y * b + control_b.y * c + end.y * d,
                )
            }
            Self::Polyline { points } => {
                if points.is_empty() {
                    return Vec2::ZERO;
                }
                if points.len() == 1 {
                    return points[0];
                }
                let segment = ((points.len() - 1) as f32 * t.clamp(0.0, 1.0)).floor() as usize;
                let segment = segment.min(points.len() - 2);
                let local = (points.len() - 1) as f32 * t.clamp(0.0, 1.0) - segment as f32;
                let start = points[segment];
                let end = points[segment + 1];
                Vec2::new(
                    start.x + (end.x - start.x) * local,
                    start.y + (end.y - start.y) * local,
                )
            }
        }
    }

    pub fn sample(&self, count: usize) -> Vec<Vec2> {
        let count = count.max(2);
        (0..=count)
            .map(|index| self.point_at(index as f32 / count as f32))
            .collect()
    }

    pub fn bbox(&self) -> Rect {
        match self {
            Self::Cubic {
                start,
                control_a,
                control_b,
                end,
            } => {
                let mut rect = Rect::new(start.x, start.y, 0.0, 0.0);
                for point in [start, control_a, control_b, end] {
                    rect = rect.union(&Rect::new(point.x, point.y, 0.0, 0.0));
                }
                rect
            }
            Self::Polyline { points } => {
                let Some(first) = points.first().copied() else {
                    return Rect::default();
                };
                let mut rect = Rect::new(first.x, first.y, 0.0, 0.0);
                for point in points {
                    rect = rect.union(&Rect::new(point.x, point.y, 0.0, 0.0));
                }
                rect
            }
        }
    }
}
