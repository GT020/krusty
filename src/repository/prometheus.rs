//! Prometheus discovery and Istio traffic queries for the mesh graph.
//!
//! The app talks to Prometheus through the Kubernetes API service proxy, so it
//! works with in-cluster Prometheus installations without exposing a port.

use std::collections::BTreeMap;

use http::Request;
use k8s_openapi::api::core::v1::Service;
use kube::Client;
use kube::ResourceExt;
use kube::api::{Api, ListParams};
use serde::Deserialize;

use crate::models::resources::istio::{IstioTrafficGraph, build_traffic_graph};

const QUERY_WINDOW: &str = "2m";
const HTTP_QUERY: &str = r#"max by (source_workload_namespace, destination_workload_namespace) (sum by (source_workload_namespace, destination_workload_namespace, reporter) (rate(istio_requests_total{reporter=~"source|waypoint",source_workload_namespace!="",destination_workload_namespace!=""}[2m])))"#;
const TCP_QUERY: &str = r#"max by (source_workload_namespace, destination_workload_namespace) (sum by (source_workload_namespace, destination_workload_namespace, reporter) (rate(istio_tcp_connections_opened_total{reporter=~"source|destination",source_workload_namespace!="",destination_workload_namespace!=""}[2m])))"#;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrometheusEndpoint {
    pub namespace: String,
    pub service: String,
    pub port: u16,
}

/// Find the first Prometheus service in the cluster, preferring the Istio and
/// monitoring namespaces.
pub async fn discover(client: &Client) -> Result<PrometheusEndpoint, String> {
    let services: Api<Service> = Api::all(client.clone());
    let list = services
        .list(&ListParams::default())
        .await
        .map_err(|error| format!("Could not list services for Prometheus discovery: {error}"))?;

    let mut candidates = list
        .items
        .into_iter()
        .filter_map(|service| {
            let name = service.name_any();
            if !name.to_ascii_lowercase().contains("prometheus") {
                return None;
            }
            let port = http_port(&service)?;
            let namespace = service.namespace().unwrap_or_default();
            let rank = match namespace.as_str() {
                "istio-system" => 0,
                "monitoring" => 1,
                _ => 2,
            };
            Some((
                rank,
                PrometheusEndpoint {
                    namespace,
                    service: name,
                    port,
                },
            ))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.namespace.cmp(&right.1.namespace))
            .then_with(|| left.1.service.cmp(&right.1.service))
    });

    candidates
        .into_iter()
        .map(|(_, endpoint)| endpoint)
        .next()
        .ok_or_else(|| {
            "No Prometheus service was found. Install Prometheus to collect Istio traffic."
                .to_string()
        })
}

pub async fn query_traffic(
    client: &Client,
    endpoint: &PrometheusEndpoint,
) -> Result<IstioTrafficGraph, String> {
    let http = query_vector(client, endpoint, HTTP_QUERY).await?;
    let tcp = query_vector(client, endpoint, TCP_QUERY).await?;
    Ok(build_traffic_graph(http, tcp))
}

pub fn query_window() -> &'static str {
    QUERY_WINDOW
}

async fn query_vector(
    client: &Client,
    endpoint: &PrometheusEndpoint,
    query: &str,
) -> Result<Vec<(String, String, f64)>, String> {
    let path = format!(
        "/api/v1/namespaces/{}/services/http:{}:{}/proxy/api/v1/query?query={}",
        endpoint.namespace,
        endpoint.service,
        endpoint.port,
        encode_query(query)
    );
    let request = Request::get(path)
        .body(Vec::new())
        .map_err(|error| format!("Could not build Prometheus request: {error}"))?;
    let response = client
        .request::<PrometheusResponse>(request)
        .await
        .map_err(|error| {
            format!(
                "Prometheus query failed against {}/{}:{}: {error}",
                endpoint.namespace, endpoint.service, endpoint.port
            )
        })?;

    if response.status.as_deref() != Some("success") {
        return Err(response
            .error
            .unwrap_or_else(|| "Prometheus returned an unsuccessful response".to_string()));
    }
    let Some(data) = response.data else {
        return Ok(Vec::new());
    };

    Ok(data
        .result
        .into_iter()
        .filter_map(|row| {
            let source = row.metric.get("source_workload_namespace")?.clone();
            let destination = row.metric.get("destination_workload_namespace")?.clone();
            let rate = row.value.1.parse::<f64>().ok()?;
            Some((source, destination, rate))
        })
        .collect())
}

fn http_port(service: &Service) -> Option<u16> {
    let ports = service.spec.as_ref()?.ports.as_ref()?;
    ports
        .iter()
        .find(|port| {
            port.name
                .as_deref()
                .is_some_and(|name| matches!(name, "http" | "http-web" | "web"))
        })
        .or_else(|| ports.iter().find(|port| port.port == 9090))
        .map(|port| port.port as u16)
}

fn encode_query(query: &str) -> String {
    let mut encoded = String::with_capacity(query.len() * 2);
    for byte in query.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push('%');
            encoded.push_str(&format!("{byte:02X}"));
        }
    }
    encoded
}

#[derive(Deserialize)]
struct PrometheusResponse {
    status: Option<String>,
    data: Option<PrometheusData>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct PrometheusData {
    result: Vec<PrometheusResult>,
}

#[derive(Deserialize)]
struct PrometheusResult {
    #[serde(default)]
    metric: BTreeMap<String, String>,
    value: (f64, String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_promql_for_the_query_parameter() {
        let encoded = encode_query(
            r#"sum(rate(istio_requests_total{reporter="source"}[2m])) by (namespace)"#,
        );
        assert!(encoded.contains("%20"));
        assert!(encoded.contains("%7B"));
        assert!(encoded.contains("%22source%22"));
        assert!(encoded.contains("%5B2m%5D"));
    }

    #[test]
    fn prefers_named_http_ports_over_the_numeric_fallback() {
        let service: Service = serde_json::from_value(serde_json::json!({
            "metadata": { "name": "prometheus", "namespace": "istio-system" },
            "spec": {
                "ports": [
                    { "name": "metrics", "port": 9090 },
                    { "name": "http", "port": 8080 }
                ]
            }
        }))
        .expect("service");

        assert_eq!(http_port(&service), Some(8080));
    }
}
