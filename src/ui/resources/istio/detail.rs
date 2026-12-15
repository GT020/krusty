//! Istio resource details: traffic, security, telemetry, and control plane
//! fields that matter when debugging a mesh.

use gpui_kit::{AnyElement, Context};

use crate::models::resources::catalog::IstioKind;
use crate::models::resources::detail::ResourceDetail;
use crate::ui::resources::detail_common::{
    conditions_section, count, fields_section, json_section, map_section, path, text,
};

fn match_labels(selector: Option<&serde_json::Value>) -> Option<&serde_json::Value> {
    selector.and_then(|selector| selector.get("matchLabels"))
}

fn selector_labels(selector: Option<&serde_json::Value>) -> Option<&serde_json::Value> {
    selector.and_then(|selector| selector.get("labels"))
}

pub fn sections<T: 'static>(detail: &ResourceDetail, cx: &mut Context<T>) -> Vec<AnyElement> {
    let value = &detail.value;
    let spec = path(value, &["spec"]);
    let status = path(value, &["status"]);
    let mut sections = vec![fields_section(
        "Overview",
        vec![
            ("API version", text(value.get("apiVersion"))),
            (
                "Namespace",
                if detail.namespace.is_empty() {
                    "Cluster-scoped".to_string()
                } else {
                    detail.namespace.clone()
                },
            ),
            ("Name", detail.name.clone()),
            (
                "Resource version",
                text(path(value, &["metadata", "resourceVersion"])),
            ),
        ],
        cx,
    )];

    if let crate::models::ResourceKind::Istio(istio_kind) = detail.kind {
        sections.extend(kind_sections(istio_kind, spec, cx));
    }

    sections.push(fields_section(
        "Mesh placement",
        vec![
            (
                "Waypoint",
                text(path(
                    value,
                    &["metadata", "labels", "istio.io/use-waypoint"],
                )),
            ),
            (
                "Data plane mode",
                text(path(
                    value,
                    &["metadata", "labels", "istio.io/dataplane-mode"],
                )),
            ),
            (
                "Revision",
                text(path(value, &["metadata", "labels", "istio.io/rev"])),
            ),
            (
                "Export to",
                text(spec.and_then(|spec| spec.get("exportTo"))),
            ),
        ],
        cx,
    ));

    if let Some(messages) = status.and_then(|status| status.get("validationMessages")) {
        sections.push(json_section(
            "Validation messages",
            "validationMessages",
            Some(messages),
            cx,
        ));
    }
    sections.push(conditions_section(
        status.and_then(|status| status.get("conditions")),
        cx,
    ));
    sections
}

fn kind_sections<T: 'static>(
    kind: IstioKind,
    spec: Option<&serde_json::Value>,
    cx: &mut Context<T>,
) -> Vec<AnyElement> {
    match kind {
        IstioKind::VirtualServices => vec![
            fields_section(
                "Virtual service",
                vec![
                    ("Hosts", text(spec.and_then(|spec| spec.get("hosts")))),
                    ("Gateways", text(spec.and_then(|spec| spec.get("gateways")))),
                    (
                        "HTTP routes",
                        count(spec.and_then(|spec| spec.get("http"))).to_string(),
                    ),
                    (
                        "TCP routes",
                        count(spec.and_then(|spec| spec.get("tcp"))).to_string(),
                    ),
                    (
                        "TLS routes",
                        count(spec.and_then(|spec| spec.get("tls"))).to_string(),
                    ),
                ],
                cx,
            ),
            json_section(
                "HTTP routes",
                "http",
                spec.and_then(|spec| spec.get("http")),
                cx,
            ),
            json_section(
                "TCP routes",
                "tcp",
                spec.and_then(|spec| spec.get("tcp")),
                cx,
            ),
            json_section(
                "TLS routes",
                "tls",
                spec.and_then(|spec| spec.get("tls")),
                cx,
            ),
        ],
        IstioKind::DestinationRules => vec![
            fields_section(
                "Destination rule",
                vec![
                    ("Host", text(spec.and_then(|spec| spec.get("host")))),
                    (
                        "Subsets",
                        count(spec.and_then(|spec| spec.get("subsets"))).to_string(),
                    ),
                ],
                cx,
            ),
            json_section(
                "Subsets",
                "subsets",
                spec.and_then(|spec| spec.get("subsets")),
                cx,
            ),
            json_section(
                "Traffic policy",
                "trafficPolicy",
                spec.and_then(|spec| spec.get("trafficPolicy")),
                cx,
            ),
        ],
        IstioKind::Gateways => vec![
            fields_section(
                "Gateway",
                vec![
                    (
                        "Servers",
                        count(spec.and_then(|spec| spec.get("servers"))).to_string(),
                    ),
                    ("Selector", text(spec.and_then(|spec| spec.get("selector")))),
                ],
                cx,
            ),
            json_section(
                "Servers",
                "servers",
                spec.and_then(|spec| spec.get("servers")),
                cx,
            ),
            map_section("Selector", spec.and_then(|spec| spec.get("selector")), cx),
        ],
        IstioKind::ServiceEntries => vec![
            fields_section(
                "Service entry",
                vec![
                    ("Hosts", text(spec.and_then(|spec| spec.get("hosts")))),
                    (
                        "Addresses",
                        text(spec.and_then(|spec| spec.get("addresses"))),
                    ),
                    (
                        "Resolution",
                        text(spec.and_then(|spec| spec.get("resolution"))),
                    ),
                    ("Location", text(spec.and_then(|spec| spec.get("location")))),
                    (
                        "Endpoints",
                        count(spec.and_then(|spec| spec.get("endpoints"))).to_string(),
                    ),
                ],
                cx,
            ),
            json_section(
                "Ports",
                "ports",
                spec.and_then(|spec| spec.get("ports")),
                cx,
            ),
            json_section(
                "Endpoints",
                "endpoints",
                spec.and_then(|spec| spec.get("endpoints")),
                cx,
            ),
        ],
        IstioKind::Sidecars => vec![
            fields_section(
                "Sidecar scope",
                vec![
                    (
                        "Egress listeners",
                        count(spec.and_then(|spec| spec.get("egress"))).to_string(),
                    ),
                    (
                        "Ingress listeners",
                        count(spec.and_then(|spec| spec.get("ingress"))).to_string(),
                    ),
                    (
                        "Outbound traffic policy",
                        text(spec.and_then(|spec| spec.get("outboundTrafficPolicy"))),
                    ),
                ],
                cx,
            ),
            map_section(
                "Workload selector",
                selector_labels(spec.and_then(|spec| spec.get("workloadSelector"))),
                cx,
            ),
            json_section(
                "Egress",
                "egress",
                spec.and_then(|spec| spec.get("egress")),
                cx,
            ),
            json_section(
                "Ingress",
                "ingress",
                spec.and_then(|spec| spec.get("ingress")),
                cx,
            ),
        ],
        IstioKind::EnvoyFilters => vec![
            fields_section(
                "Envoy filter",
                vec![
                    (
                        "Apply to",
                        text(
                            spec.and_then(|spec| spec.get("configPatches"))
                                .and_then(|patches| patches.get(0))
                                .and_then(|patch| patch.get("applyTo")),
                        ),
                    ),
                    ("Priority", text(spec.and_then(|spec| spec.get("priority")))),
                    (
                        "Patches",
                        count(spec.and_then(|spec| spec.get("configPatches"))).to_string(),
                    ),
                ],
                cx,
            ),
            map_section(
                "Workload selector",
                selector_labels(spec.and_then(|spec| spec.get("workloadSelector"))),
                cx,
            ),
            json_section(
                "Config patches",
                "configPatches",
                spec.and_then(|spec| spec.get("configPatches")),
                cx,
            ),
        ],
        IstioKind::ProxyConfigs => vec![
            fields_section(
                "Proxy config",
                vec![
                    (
                        "Concurrency",
                        text(spec.and_then(|spec| spec.get("concurrency"))),
                    ),
                    (
                        "Environment variables",
                        count(spec.and_then(|spec| spec.get("environmentVariables"))).to_string(),
                    ),
                ],
                cx,
            ),
            map_section(
                "Selector",
                match_labels(spec.and_then(|spec| spec.get("selector"))),
                cx,
            ),
            json_section(
                "Environment",
                "environmentVariables",
                spec.and_then(|spec| spec.get("environmentVariables")),
                cx,
            ),
        ],
        IstioKind::WorkloadEntries => vec![
            fields_section(
                "Workload entry",
                vec![
                    ("Address", text(spec.and_then(|spec| spec.get("address")))),
                    (
                        "Service account",
                        text(spec.and_then(|spec| spec.get("serviceAccount"))),
                    ),
                    ("Network", text(spec.and_then(|spec| spec.get("network")))),
                    ("Locality", text(spec.and_then(|spec| spec.get("locality")))),
                    ("Weight", text(spec.and_then(|spec| spec.get("weight")))),
                ],
                cx,
            ),
            json_section(
                "Ports",
                "ports",
                spec.and_then(|spec| spec.get("ports")),
                cx,
            ),
            map_section("Labels", spec.and_then(|spec| spec.get("labels")), cx),
        ],
        IstioKind::WorkloadGroups => vec![
            fields_section(
                "Workload group",
                vec![
                    (
                        "Service account",
                        text(path(
                            spec.unwrap_or(&serde_json::Value::Null),
                            &["template", "serviceAccount"],
                        )),
                    ),
                    (
                        "Ports",
                        count(path(
                            spec.unwrap_or(&serde_json::Value::Null),
                            &["template", "ports"],
                        ))
                        .to_string(),
                    ),
                ],
                cx,
            ),
            json_section(
                "Template",
                "template",
                spec.and_then(|spec| spec.get("template")),
                cx,
            ),
        ],
        IstioKind::AuthorizationPolicies => vec![
            fields_section(
                "Authorization policy",
                vec![
                    ("Action", text(spec.and_then(|spec| spec.get("action")))),
                    ("Provider", text(spec.and_then(|spec| spec.get("provider")))),
                    (
                        "Rules",
                        count(spec.and_then(|spec| spec.get("rules"))).to_string(),
                    ),
                ],
                cx,
            ),
            map_section(
                "Target selector",
                match_labels(spec.and_then(|spec| spec.get("selector"))),
                cx,
            ),
            json_section(
                "Rules",
                "rules",
                spec.and_then(|spec| spec.get("rules")),
                cx,
            ),
        ],
        IstioKind::PeerAuthentications => vec![
            fields_section(
                "Peer authentication",
                vec![
                    (
                        "mTLS mode",
                        text(
                            spec.and_then(|spec| spec.get("mtls"))
                                .and_then(|mtls| mtls.get("mode")),
                        ),
                    ),
                    (
                        "Port overrides",
                        count(spec.and_then(|spec| spec.get("portLevelMtls"))).to_string(),
                    ),
                ],
                cx,
            ),
            map_section(
                "Target selector",
                match_labels(spec.and_then(|spec| spec.get("selector"))),
                cx,
            ),
            json_section(
                "Port-level mTLS",
                "portLevelMtls",
                spec.and_then(|spec| spec.get("portLevelMtls")),
                cx,
            ),
        ],
        IstioKind::RequestAuthentications => vec![
            fields_section(
                "Request authentication",
                vec![(
                    "JWT rules",
                    count(spec.and_then(|spec| spec.get("jwtRules"))).to_string(),
                )],
                cx,
            ),
            map_section(
                "Target selector",
                match_labels(spec.and_then(|spec| spec.get("selector"))),
                cx,
            ),
            json_section(
                "JWT rules",
                "jwtRules",
                spec.and_then(|spec| spec.get("jwtRules")),
                cx,
            ),
        ],
        IstioKind::Telemetries => vec![
            fields_section(
                "Telemetry",
                vec![
                    (
                        "Metrics",
                        count(spec.and_then(|spec| spec.get("metrics"))).to_string(),
                    ),
                    (
                        "Tracing",
                        count(spec.and_then(|spec| spec.get("tracing"))).to_string(),
                    ),
                    (
                        "Access logging",
                        count(spec.and_then(|spec| spec.get("accessLogging"))).to_string(),
                    ),
                ],
                cx,
            ),
            map_section(
                "Target selector",
                match_labels(spec.and_then(|spec| spec.get("selector"))),
                cx,
            ),
            json_section(
                "Metrics",
                "metrics",
                spec.and_then(|spec| spec.get("metrics")),
                cx,
            ),
            json_section(
                "Tracing",
                "tracing",
                spec.and_then(|spec| spec.get("tracing")),
                cx,
            ),
            json_section(
                "Access logging",
                "accessLogging",
                spec.and_then(|spec| spec.get("accessLogging")),
                cx,
            ),
        ],
        IstioKind::WasmPlugins => vec![
            fields_section(
                "Wasm plugin",
                vec![
                    ("URL", text(spec.and_then(|spec| spec.get("url")))),
                    ("Phase", text(spec.and_then(|spec| spec.get("phase")))),
                    (
                        "Image pull policy",
                        text(spec.and_then(|spec| spec.get("imagePullPolicy"))),
                    ),
                    ("Priority", text(spec.and_then(|spec| spec.get("priority")))),
                ],
                cx,
            ),
            map_section(
                "Target selector",
                match_labels(spec.and_then(|spec| spec.get("selector"))),
                cx,
            ),
            json_section(
                "Plugin configuration",
                "pluginConfig",
                spec.and_then(|spec| spec.get("pluginConfig")),
                cx,
            ),
        ],
        IstioKind::TrafficExtensions => vec![
            fields_section(
                "Traffic extension",
                vec![
                    ("Phase", text(spec.and_then(|spec| spec.get("phase")))),
                    (
                        "Targets",
                        count(spec.and_then(|spec| spec.get("targetRefs"))).to_string(),
                    ),
                ],
                cx,
            ),
            map_section(
                "Selector",
                match_labels(spec.and_then(|spec| spec.get("selector"))),
                cx,
            ),
            json_section(
                "Targets",
                "targetRefs",
                spec.and_then(|spec| spec.get("targetRefs")),
                cx,
            ),
            json_section("Lua", "lua", spec.and_then(|spec| spec.get("lua")), cx),
            json_section("Wasm", "wasm", spec.and_then(|spec| spec.get("wasm")), cx),
            json_section(
                "Match",
                "match",
                spec.and_then(|spec| spec.get("match")),
                cx,
            ),
        ],
        IstioKind::IstioOperators => vec![
            fields_section(
                "Istio operator",
                vec![
                    ("Profile", text(spec.and_then(|spec| spec.get("profile")))),
                    (
                        "Version tag",
                        text(path(spec.unwrap_or(&serde_json::Value::Null), &["tag"])),
                    ),
                    (
                        "Hub",
                        text(path(spec.unwrap_or(&serde_json::Value::Null), &["hub"])),
                    ),
                    (
                        "Components",
                        text(path(
                            spec.unwrap_or(&serde_json::Value::Null),
                            &["components"],
                        )),
                    ),
                ],
                cx,
            ),
            json_section(
                "Components",
                "components",
                spec.and_then(|spec| spec.get("components")),
                cx,
            ),
            json_section(
                "Mesh config",
                "meshConfig",
                spec.and_then(|spec| spec.get("meshConfig")),
                cx,
            ),
        ],
    }
}
