//! Istio mesh visibility summary derived from live cluster snapshots.

use std::collections::BTreeMap;

use k8s_openapi::api::apps::v1::{DaemonSet, Deployment};
use k8s_openapi::api::core::v1::{Namespace, Pod};
use kube::ResourceExt;

use crate::models::SnapshotPhase;
use crate::models::resources::catalog::IstioKind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeshComponent {
    pub name: String,
    pub namespace: String,
    pub role: &'static str,
    pub ready: usize,
    pub total: usize,
    pub version: String,
    pub status: String,
    pub healthy: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeshNamespace {
    pub name: String,
    pub mode: &'static str,
    pub waypoint: String,
    pub revision: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeshResourceCount {
    pub kind: IstioKind,
    pub count: usize,
    pub invalid: usize,
    pub phase: SnapshotPhase,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IstioMeshStats {
    pub installed: bool,
    pub version: String,
    pub control_plane_namespace: String,
    pub total_namespaces: usize,
    pub components: Vec<MeshComponent>,
    pub namespaces: Vec<MeshNamespace>,
    pub resources: Vec<MeshResourceCount>,
    pub sidecar_pods: usize,
    pub ambient_pods: usize,
    pub waypoint_pods: usize,
    pub invalid_resources: usize,
}

impl IstioMeshStats {
    pub fn control_plane(&self) -> Vec<&MeshComponent> {
        self.components
            .iter()
            .filter(|component| component.role == "Control plane")
            .collect()
    }

    pub fn ztunnel(&self) -> Vec<&MeshComponent> {
        self.components
            .iter()
            .filter(|component| component.role == "ztunnel")
            .collect()
    }

    pub fn ztunnel_ready(&self) -> (usize, usize) {
        self.ztunnel()
            .iter()
            .fold((0, 0), |(ready, total), component| {
                (ready + component.ready, total + component.total)
            })
    }

    pub fn control_plane_ready(&self) -> (usize, usize) {
        self.control_plane()
            .iter()
            .fold((0, 0), |(ready, total), component| {
                (ready + component.ready, total + component.total)
            })
    }

    pub fn ambient_namespaces(&self) -> usize {
        self.namespaces
            .iter()
            .filter(|namespace| namespace.mode == "Ambient")
            .count()
    }

    pub fn sidecar_namespaces(&self) -> usize {
        self.namespaces
            .iter()
            .filter(|namespace| namespace.mode == "Sidecar")
            .count()
    }
}

/// Build one mesh summary from the typed objects in the shared stores.
pub fn summarize<'a>(
    namespaces: impl IntoIterator<Item = &'a Namespace>,
    pods: impl IntoIterator<Item = &'a Pod>,
    deployments: impl IntoIterator<Item = &'a Deployment>,
    daemonsets: impl IntoIterator<Item = &'a DaemonSet>,
    resources: Vec<MeshResourceCount>,
) -> IstioMeshStats {
    let mut components = Vec::new();
    for deployment in deployments {
        if let Some(role) = deployment_role(deployment) {
            let (name, namespace) = (deployment.name_any(), deployment.namespace());
            let desired = deployment
                .spec
                .as_ref()
                .and_then(|spec| spec.replicas)
                .unwrap_or(0) as usize;
            let ready = deployment
                .status
                .as_ref()
                .and_then(|status| status.ready_replicas)
                .unwrap_or(0)
                .max(0) as usize;
            let version = deployment
                .spec
                .as_ref()
                .and_then(|spec| spec.template.spec.as_ref())
                .and_then(|spec| spec.containers.first())
                .map(|container| image_version(&container.image.clone().unwrap_or_default()))
                .unwrap_or_default();
            components.push(component(
                name,
                namespace.unwrap_or_default(),
                role,
                ready,
                desired,
                version,
            ));
        }
    }
    for daemonset in daemonsets {
        if let Some(role) = daemonset_role(daemonset) {
            let (name, namespace) = (daemonset.name_any(), daemonset.namespace());
            let status = daemonset.status.as_ref();
            let desired = status
                .map(|status| status.desired_number_scheduled)
                .unwrap_or(0) as usize;
            let ready = status.map(|status| status.number_ready).unwrap_or(0) as usize;
            let version = daemonset
                .spec
                .as_ref()
                .and_then(|spec| spec.template.spec.as_ref())
                .and_then(|spec| spec.containers.first())
                .map(|container| image_version(&container.image.clone().unwrap_or_default()))
                .unwrap_or_default();
            components.push(component(
                name,
                namespace.unwrap_or_default(),
                role,
                ready,
                desired,
                version,
            ));
        }
    }
    components.sort_by(|left, right| {
        left.role
            .cmp(right.role)
            .then_with(|| left.namespace.cmp(&right.namespace))
            .then_with(|| left.name.cmp(&right.name))
    });

    let mut namespace_modes = BTreeMap::new();
    let mut mesh_namespaces = Vec::new();
    let mut total_namespaces = 0;
    for namespace in namespaces {
        total_namespaces += 1;
        let labels = namespace.labels();
        let ambient = labels
            .get("istio.io/dataplane-mode")
            .is_some_and(|mode| mode == "ambient");
        let revision = labels
            .get("istio.io/rev")
            .or_else(|| labels.get("istio-injection"))
            .cloned()
            .unwrap_or_default();
        let sidecar = labels
            .get("istio-injection")
            .is_some_and(|value| value == "enabled")
            || labels.contains_key("istio.io/rev");
        let waypoint = labels
            .get("istio.io/use-waypoint")
            .cloned()
            .unwrap_or_default();
        namespace_modes.insert(namespace.name_any(), ambient);
        if ambient || sidecar || !waypoint.is_empty() {
            let mode = if ambient {
                "Ambient"
            } else if sidecar {
                "Sidecar"
            } else {
                "Not enrolled"
            };
            mesh_namespaces.push(MeshNamespace {
                name: namespace.name_any(),
                mode,
                waypoint,
                revision,
            });
        }
    }
    mesh_namespaces.sort_by(|left, right| {
        mode_rank(left.mode)
            .cmp(&mode_rank(right.mode))
            .then_with(|| left.name.cmp(&right.name))
    });

    let mut sidecar_pods = 0;
    let mut ambient_pods = 0;
    let mut waypoint_pods = 0;
    for pod in pods {
        let labels = pod.labels();
        if labels.contains_key("gateway.networking.k8s.io/gateway-name")
            || labels.contains_key("istio.io/gateway-name")
        {
            waypoint_pods += 1;
        }
        if labels
            .get("istio.io/dataplane-mode")
            .is_some_and(|mode| mode == "none")
        {
            continue;
        }
        let namespace_ambient = namespace_modes
            .get(&pod.namespace().unwrap_or_default())
            .copied()
            .unwrap_or(false);
        let pod_mode = labels.get("istio.io/dataplane-mode").map(String::as_str);
        let ambient = match pod_mode {
            Some("none") => false,
            Some("ambient") => true,
            _ => namespace_ambient,
        };
        let sidecar = pod
            .spec
            .as_ref()
            .and_then(|spec| spec.containers.iter().find(|c| c.name == "istio-proxy"))
            .is_some()
            || pod.annotations().contains_key("sidecar.istio.io/status");
        if sidecar {
            sidecar_pods += 1;
        } else if ambient {
            ambient_pods += 1;
        }
    }

    let mut invalid_resources = 0;
    for resource in &resources {
        invalid_resources += resource.invalid;
    }

    let control_plane_namespace = components
        .iter()
        .find(|component| component.role == "Control plane")
        .map(|component| component.namespace.clone())
        .unwrap_or_default();
    let version = components
        .iter()
        .find(|component| component.role == "Control plane")
        .map(|component| component.version.clone())
        .unwrap_or_default();
    let installed = !components.is_empty()
        || !mesh_namespaces.is_empty()
        || resources.iter().any(|resource| resource.count > 0);

    IstioMeshStats {
        installed,
        version,
        control_plane_namespace,
        total_namespaces,
        components,
        namespaces: mesh_namespaces,
        resources,
        sidecar_pods,
        ambient_pods,
        waypoint_pods,
        invalid_resources,
    }
}

fn component(
    name: String,
    namespace: String,
    role: &'static str,
    ready: usize,
    total: usize,
    version: String,
) -> MeshComponent {
    let healthy = total > 0 && ready >= total;
    let status = if healthy {
        "ready"
    } else if ready == 0 {
        "notready"
    } else {
        "progressing"
    };
    MeshComponent {
        name,
        namespace,
        role,
        ready,
        total,
        version,
        status: status.to_string(),
        healthy,
    }
}

fn deployment_role(deployment: &Deployment) -> Option<&'static str> {
    let name = deployment.name_any();
    let labels = deployment.labels();
    if name == "istiod"
        || name.starts_with("istiod-")
        || labels.get("app").is_some_and(|value| value == "istiod")
    {
        return Some("Control plane");
    }
    if name.contains("ingressgateway") {
        return Some("Ingress gateway");
    }
    if name.contains("egressgateway") {
        return Some("Egress gateway");
    }
    if labels.contains_key("gateway.networking.k8s.io/gateway-name")
        || labels.contains_key("istio.io/gateway-name")
    {
        return Some("Waypoint");
    }
    None
}

fn daemonset_role(daemonset: &DaemonSet) -> Option<&'static str> {
    let name = daemonset.name_any();
    if name.contains("ztunnel") {
        return Some("ztunnel");
    }
    if name.contains("istio-cni") || name.contains("istio_cni") {
        return Some("CNI");
    }
    None
}

fn image_version(image: &str) -> String {
    let image = image.split('@').next().unwrap_or(image);
    let last = image.rsplit('/').next().unwrap_or(image);
    let tag = last.split_once(':').map(|(_, tag)| tag).unwrap_or_default();
    tag.strip_suffix("-distroless").unwrap_or(tag).to_string()
}

fn mode_rank(mode: &str) -> u8 {
    match mode {
        "Ambient" => 0,
        "Sidecar" => 1,
        _ => 2,
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct TrafficEdge {
    pub source: String,
    pub destination: String,
    pub requests_per_second: f64,
    pub connections_per_second: f64,
}

impl TrafficEdge {
    /// HTTP request rate when available, otherwise the L4 connection rate.
    pub fn weight(&self) -> f64 {
        if self.requests_per_second > 0.0 {
            self.requests_per_second
        } else {
            self.connections_per_second
        }
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct IstioTrafficGraph {
    pub edges: Vec<TrafficEdge>,
    pub max_rate: f64,
    pub has_http: bool,
    pub has_tcp: bool,
}

/// Merge HTTP and TCP samples into one namespace-to-namespace edge list.
pub fn build_traffic_graph(
    http: impl IntoIterator<Item = (String, String, f64)>,
    tcp: impl IntoIterator<Item = (String, String, f64)>,
) -> IstioTrafficGraph {
    let mut edges: BTreeMap<(String, String), TrafficEdge> = BTreeMap::new();
    let mut has_http = false;
    let mut has_tcp = false;

    for (source, destination, rate) in http {
        if !valid_flow(&source, &destination, rate) {
            continue;
        }
        has_http = true;
        let edge = edges
            .entry((source.clone(), destination.clone()))
            .or_insert_with(|| TrafficEdge {
                source,
                destination,
                ..TrafficEdge::default()
            });
        edge.requests_per_second += rate;
    }
    for (source, destination, rate) in tcp {
        if !valid_flow(&source, &destination, rate) {
            continue;
        }
        has_tcp = true;
        let edge = edges
            .entry((source.clone(), destination.clone()))
            .or_insert_with(|| TrafficEdge {
                source,
                destination,
                ..TrafficEdge::default()
            });
        edge.connections_per_second += rate;
    }

    let mut edges = edges.into_values().collect::<Vec<_>>();
    edges.sort_by(|left, right| {
        right
            .weight()
            .total_cmp(&left.weight())
            .then_with(|| left.source.cmp(&right.source))
            .then_with(|| left.destination.cmp(&right.destination))
    });
    let max_rate = edges
        .iter()
        .map(TrafficEdge::weight)
        .fold(0.0_f64, f64::max);

    IstioTrafficGraph {
        edges,
        max_rate,
        has_http,
        has_tcp,
    }
}

fn valid_flow(source: &str, destination: &str, rate: f64) -> bool {
    !source.is_empty() && !destination.is_empty() && rate.is_finite() && rate > 0.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::api::apps::v1::{
        DaemonSetSpec, DaemonSetStatus, DeploymentSpec, DeploymentStatus,
    };
    use k8s_openapi::api::core::v1::{
        Container, NamespaceSpec, PodSpec, PodStatus, PodTemplateSpec,
    };
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;

    fn namespace(name: &str, labels: &[(&str, &str)]) -> Namespace {
        Namespace {
            metadata: ObjectMeta {
                name: Some(name.to_string()),
                labels: Some(
                    labels
                        .iter()
                        .map(|(key, value)| (key.to_string(), value.to_string()))
                        .collect(),
                ),
                ..Default::default()
            },
            spec: Some(NamespaceSpec::default()),
            status: None,
        }
    }

    fn pod(name: &str, namespace: &str, container: &str) -> Pod {
        Pod {
            metadata: ObjectMeta {
                name: Some(name.to_string()),
                namespace: Some(namespace.to_string()),
                labels: Some(BTreeMap::new()),
                ..Default::default()
            },
            spec: Some(PodSpec {
                containers: vec![Container {
                    name: container.to_string(),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            status: Some(PodStatus::default()),
        }
    }

    fn deployment(name: &str, namespace: &str, image: &str) -> Deployment {
        Deployment {
            metadata: ObjectMeta {
                name: Some(name.to_string()),
                namespace: Some(namespace.to_string()),
                ..Default::default()
            },
            spec: Some(DeploymentSpec {
                replicas: Some(1),
                template: PodTemplateSpec {
                    spec: Some(PodSpec {
                        containers: vec![Container {
                            name: "istiod".to_string(),
                            image: Some(image.to_string()),
                            ..Default::default()
                        }],
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                ..Default::default()
            }),
            status: Some(DeploymentStatus {
                ready_replicas: Some(1),
                ..Default::default()
            }),
        }
    }

    #[test]
    fn detects_ambient_and_sidecar_enrollment() {
        let stats = summarize(
            &[
                namespace("default", &[("istio.io/dataplane-mode", "ambient")]),
                namespace("legacy", &[("istio-injection", "enabled")]),
                namespace("plain", &[]),
            ],
            &[],
            &[],
            &[],
            Vec::new(),
        );

        assert_eq!(stats.ambient_namespaces(), 1);
        assert_eq!(stats.sidecar_namespaces(), 1);
        assert_eq!(stats.total_namespaces, 3);
        assert!(stats.installed);
    }

    #[test]
    fn counts_sidecar_and_ambient_pods() {
        let stats = summarize(
            &[
                namespace("default", &[("istio.io/dataplane-mode", "ambient")]),
                namespace("legacy", &[("istio-injection", "enabled")]),
            ],
            &[
                pod("api", "default", "app"),
                pod("web", "legacy", "app"),
                pod("sidecar", "legacy", "istio-proxy"),
            ],
            &[],
            &[],
            Vec::new(),
        );

        assert_eq!(stats.ambient_pods, 1);
        assert_eq!(stats.sidecar_pods, 1);
    }

    #[test]
    fn ignores_infrastructure_pods_for_workload_counts() {
        let mut ztunnel = pod("ztunnel-node", "istio-system", "istio-proxy");
        ztunnel.metadata.labels = Some(BTreeMap::from([(
            "istio.io/dataplane-mode".to_string(),
            "none".to_string(),
        )]));
        let mut waypoint = pod("waypoint-abc", "default", "istio-proxy");
        waypoint.metadata.labels = Some(BTreeMap::from([
            ("istio.io/dataplane-mode".to_string(), "none".to_string()),
            (
                "gateway.networking.k8s.io/gateway-name".to_string(),
                "waypoint".to_string(),
            ),
        ]));

        let stats = summarize(
            &[namespace("default", &[])],
            &[ztunnel, waypoint],
            &[],
            &[],
            Vec::new(),
        );

        assert_eq!(stats.sidecar_pods, 0);
        assert_eq!(stats.ambient_pods, 0);
        assert_eq!(stats.waypoint_pods, 1);
    }

    #[test]
    fn builds_namespace_graph_from_http_and_tcp_samples() {
        let graph = build_traffic_graph(
            [
                ("client".into(), "bookinfo".into(), 12.0),
                ("client".into(), "bookinfo".into(), 3.0),
                ("legacy".into(), "bookinfo".into(), 4.0),
            ],
            [
                ("client".into(), "bookinfo".into(), 20.0),
                ("bookinfo".into(), "bookinfo".into(), 8.0),
            ],
        );

        assert!(graph.has_http);
        assert!(graph.has_tcp);
        assert_eq!(graph.edges.len(), 3);
        assert_eq!(graph.max_rate, 15.0);
        assert_eq!(graph.edges[0].source, "client");
        assert_eq!(graph.edges[0].destination, "bookinfo");
        assert_eq!(graph.edges[0].requests_per_second, 15.0);
        assert_eq!(graph.edges[0].connections_per_second, 20.0);
        assert_eq!(graph.edges[0].weight(), 15.0);
        assert_eq!(graph.edges[1].weight(), 8.0);
        assert_eq!(graph.edges[2].weight(), 4.0);
    }

    #[test]
    fn ignores_invalid_traffic_samples() {
        let graph = build_traffic_graph(
            [
                (String::new(), "bookinfo".into(), 1.0),
                ("client".into(), String::new(), 1.0),
                ("client".into(), "bookinfo".into(), f64::NAN),
                ("client".into(), "bookinfo".into(), -1.0),
            ],
            Vec::new(),
        );

        assert!(!graph.has_http);
        assert!(graph.edges.is_empty());
        assert_eq!(graph.max_rate, 0.0);
    }

    #[test]
    fn l4_only_edges_use_connection_rate_for_weight() {
        let graph = build_traffic_graph(Vec::new(), [("client".into(), "bookinfo".into(), 6.5)]);

        assert!(!graph.has_http);
        assert!(graph.has_tcp);
        assert_eq!(graph.edges[0].weight(), 6.5);
    }

    #[test]
    fn strips_registry_and_distroless_suffix_from_images() {
        assert_eq!(
            image_version("docker.io/istio/install-cni:1.32.0-distroless"),
            "1.32.0"
        );
        assert_eq!(image_version("docker.io/istio/pilot:1.31.2"), "1.31.2");
        assert_eq!(image_version("nginx"), "");
    }

    #[test]
    fn summarizes_control_plane_and_ztunnel_health() {
        let mut daemonset = DaemonSet {
            metadata: ObjectMeta {
                name: Some("ztunnel".to_string()),
                namespace: Some("istio-system".to_string()),
                ..Default::default()
            },
            spec: Some(DaemonSetSpec::default()),
            status: Some(DaemonSetStatus {
                desired_number_scheduled: 3,
                number_ready: 2,
                ..Default::default()
            }),
        };
        daemonset.spec = Some(DaemonSetSpec {
            template: PodTemplateSpec {
                spec: Some(PodSpec {
                    containers: vec![Container {
                        name: "ztunnel".to_string(),
                        image: Some("docker.io/istio/ztunnel:1.32.0".to_string()),
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                ..Default::default()
            },
            ..Default::default()
        });

        let stats = summarize(
            &[],
            &[],
            &[deployment(
                "istiod",
                "istio-system",
                "docker.io/istio/pilot:1.32.0",
            )],
            &[daemonset],
            Vec::new(),
        );

        assert_eq!(stats.version, "1.32.0");
        assert_eq!(stats.control_plane_namespace, "istio-system");
        assert_eq!(stats.control_plane_ready(), (1, 1));
        assert_eq!(stats.ztunnel_ready(), (2, 3));
        assert!(!stats.ztunnel()[0].healthy);
    }
}
