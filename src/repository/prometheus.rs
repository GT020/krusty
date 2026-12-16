//! Prometheus-compatible metrics access for the Istio traffic graph.
//!
//! The graph can query an explicitly configured exporter, either directly over
//! HTTP(S) or through the Kubernetes API service proxy. With no exporter
//! configured, the first in-cluster Prometheus service is discovered
//! automatically.

use std::collections::BTreeMap;
use std::time::Duration;

use http::Request;
use k8s_openapi::api::core::v1::Service;
use kube::Client;
use kube::ResourceExt;
use kube::api::{Api, ListParams};
use serde::Deserialize;

use crate::graph::{MetricRow, RawTelemetry};

const QUERY_WINDOW: &str = "2m";
const QUERY_TIMEOUT: Duration = Duration::from_secs(20);
const HTTP_QUERY: &str = r#"max by (source_workload, source_workload_namespace, source_app, destination_workload, destination_workload_namespace, destination_service, destination_service_namespace, destination_app, request_protocol, response_code, connection_security_policy) (sum by (source_workload, source_workload_namespace, source_app, destination_workload, destination_workload_namespace, destination_service, destination_service_namespace, destination_app, request_protocol, response_code, connection_security_policy, reporter) (rate(istio_requests_total{reporter=~"source|waypoint",source_workload_namespace!="",destination_workload_namespace!=""}[2m])))"#;
const TCP_QUERY: &str = r#"max by (source_workload, source_workload_namespace, source_app, destination_workload, destination_workload_namespace, destination_service, destination_service_namespace, destination_app, connection_security_policy) (sum by (source_workload, source_workload_namespace, source_app, destination_workload, destination_workload_namespace, destination_service, destination_service_namespace, destination_app, connection_security_policy, reporter) (rate(istio_tcp_connections_opened_total{reporter=~"source|destination",source_workload_namespace!="",destination_workload_namespace!=""}[2m])))"#;
const LATENCY_QUERY_50: &str = r#"max by (source_workload, source_workload_namespace, source_app, destination_workload, destination_workload_namespace, destination_service, destination_service_namespace, destination_app) (histogram_quantile(0.50, sum by (le, source_workload, source_workload_namespace, source_app, destination_workload, destination_workload_namespace, destination_service, destination_service_namespace, destination_app) (rate(istio_request_duration_milliseconds_bucket{reporter=~"source|waypoint",source_workload_namespace!="",destination_workload_namespace!=""}[2m]))))"#;
const LATENCY_QUERY_95: &str = r#"max by (source_workload, source_workload_namespace, source_app, destination_workload, destination_workload_namespace, destination_service, destination_service_namespace, destination_app) (histogram_quantile(0.95, sum by (le, source_workload, source_workload_namespace, source_app, destination_workload, destination_workload_namespace, destination_service, destination_service_namespace, destination_app) (rate(istio_request_duration_milliseconds_bucket{reporter=~"source|waypoint",source_workload_namespace!="",destination_workload_namespace!=""}[2m]))))"#;
const LATENCY_QUERY_99: &str = r#"max by (source_workload, source_workload_namespace, source_app, destination_workload, destination_workload_namespace, destination_service, destination_service_namespace, destination_app) (histogram_quantile(0.99, sum by (le, source_workload, source_workload_namespace, source_app, destination_workload, destination_workload_namespace, destination_service, destination_service_namespace, destination_app) (rate(istio_request_duration_milliseconds_bucket{reporter=~"source|waypoint",source_workload_namespace!="",destination_workload_namespace!=""}[2m]))))"#;

/// User-selected source for the traffic graph metrics.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MetricsSource {
    /// Discover an in-cluster Prometheus service and query it through the
    /// Kubernetes API proxy.
    #[default]
    Auto,
    /// Direct Prometheus-compatible base URL (Prometheus, Thanos, Mimir,
    /// VictoriaMetrics, ...).
    Url(String),
    /// In-cluster service queried through the Kubernetes API proxy.
    Service {
        namespace: String,
        name: String,
        port: u16,
    },
}

impl MetricsSource {
    pub fn label(&self) -> String {
        match self {
            Self::Auto => "auto-discovered in-cluster Prometheus".to_string(),
            Self::Url(url) => url.clone(),
            Self::Service {
                namespace,
                name,
                port,
            } => format!("{namespace}/{name}:{port}"),
        }
    }

    /// Canonical settings representation for an explicitly configured source.
    /// The auto-discovery source is represented by the default setting instead.
    pub fn config_string(&self) -> String {
        match self {
            Self::Auto => String::new(),
            Self::Url(url) => url.clone(),
            Self::Service {
                namespace,
                name,
                port,
            } => format!("{namespace}/{name}:{port}"),
        }
    }
}

/// Parse the configured exporter string.
///
/// Accepted forms:
/// - empty: auto-discover in-cluster Prometheus,
/// - `http(s)://host[:port][/path]`: direct Prometheus-compatible API,
/// - `namespace/service[:port]`: in-cluster service via the API proxy
///   (port defaults to 9090).
pub fn parse_source(raw: &str) -> Result<MetricsSource, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(MetricsSource::Auto);
    }

    if raw.to_ascii_lowercase().starts_with("http://")
        || raw.to_ascii_lowercase().starts_with("https://")
    {
        let url = raw.trim_end_matches('/');
        let host = url
            .split_once("://")
            .map(|(_, host)| host)
            .unwrap_or_default();
        if host.is_empty() || host.starts_with('/') || raw.chars().any(char::is_whitespace) {
            return Err("Enter a valid http:// or https:// exporter URL.".to_string());
        }
        return Ok(MetricsSource::Url(url.to_string()));
    }

    let (namespace, service_port) = raw.split_once('/').ok_or_else(|| {
        "Use http(s)://host:port, namespace/service:port, or leave empty for auto-discovery."
            .to_string()
    })?;
    let (name, port) = match service_port.rsplit_once(':') {
        Some((name, port)) => {
            let port = port
                .parse::<u16>()
                .map_err(|_| format!("Invalid exporter port `{port}`."))?;
            if port == 0 {
                return Err("Exporter port must be between 1 and 65535.".to_string());
            }
            (name, port)
        }
        None => (service_port, 9090),
    };
    if namespace.is_empty()
        || name.is_empty()
        || namespace.chars().any(char::is_whitespace)
        || name.chars().any(char::is_whitespace)
    {
        return Err("Enter an in-cluster exporter as namespace/service:port.".to_string());
    }

    Ok(MetricsSource::Service {
        namespace: namespace.to_string(),
        name: name.to_string(),
        port,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrometheusEndpoint {
    Proxy {
        namespace: String,
        name: String,
        port: u16,
    },
    Url(String),
}

impl PrometheusEndpoint {
    pub fn label(&self) -> String {
        match self {
            Self::Proxy {
                namespace,
                name,
                port,
            } => format!("{namespace}/{name}:{port}"),
            Self::Url(url) => url.clone(),
        }
    }
}

/// Resolve the configured source into a queryable endpoint.
pub async fn resolve(
    client: &Client,
    source: &MetricsSource,
) -> Result<PrometheusEndpoint, String> {
    match source {
        MetricsSource::Auto => discover(client).await,
        MetricsSource::Url(url) => Ok(PrometheusEndpoint::Url(url.clone())),
        MetricsSource::Service {
            namespace,
            name,
            port,
        } => Ok(PrometheusEndpoint::Proxy {
            namespace: namespace.clone(),
            name: name.clone(),
            port: *port,
        }),
    }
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
                PrometheusEndpoint::Proxy {
                    namespace,
                    name,
                    port,
                },
            ))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.label().cmp(&right.1.label()))
    });

    candidates
        .into_iter()
        .map(|(_, endpoint)| endpoint)
        .next()
        .ok_or_else(|| {
            "No Prometheus service was found. Configure a metrics exporter in Settings, or install Prometheus to collect Istio traffic."
                .to_string()
        })
}

pub async fn query_traffic(
    client: &Client,
    endpoint: &PrometheusEndpoint,
) -> Result<RawTelemetry, String> {
    let http_client = match endpoint {
        PrometheusEndpoint::Url(_) => Some(
            reqwest::Client::builder()
                .timeout(QUERY_TIMEOUT)
                .build()
                .map_err(|error| format!("Could not build metrics HTTP client: {error}"))?,
        ),
        PrometheusEndpoint::Proxy { .. } => None,
    };

    let http = query_vector(client, endpoint, HTTP_QUERY, http_client.as_ref()).await?;
    let tcp = query_vector(client, endpoint, TCP_QUERY, http_client.as_ref()).await?;
    // Latency can be absent on L4-only/ambient meshes.
    let mut latency = Vec::new();
    for (query, quantile) in [
        (LATENCY_QUERY_50, "0.5"),
        (LATENCY_QUERY_95, "0.95"),
        (LATENCY_QUERY_99, "0.99"),
    ] {
        let mut rows = optional_query(client, endpoint, query, http_client.as_ref()).await;
        for row in &mut rows {
            row.labels
                .insert("quantile".to_string(), quantile.to_string());
        }
        latency.extend(rows);
    }
    Ok(RawTelemetry {
        http,
        tcp,
        latency,
        window: QUERY_WINDOW.to_string(),
    })
}

pub fn query_window() -> &'static str {
    QUERY_WINDOW
}

async fn optional_query(
    client: &Client,
    endpoint: &PrometheusEndpoint,
    query: &str,
    http_client: Option<&reqwest::Client>,
) -> Vec<MetricRow> {
    match query_vector(client, endpoint, query, http_client).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::debug!(
                endpoint = %endpoint.label(),
                %error,
                "metrics: optional Istio metric query failed"
            );
            Vec::new()
        }
    }
}

async fn query_vector(
    client: &Client,
    endpoint: &PrometheusEndpoint,
    query: &str,
    http_client: Option<&reqwest::Client>,
) -> Result<Vec<MetricRow>, String> {
    let response = match endpoint {
        PrometheusEndpoint::Proxy {
            namespace,
            name,
            port,
        } => query_proxy(client, namespace, name, *port, query).await?,
        PrometheusEndpoint::Url(url) => {
            let http =
                http_client.ok_or_else(|| "Metrics HTTP client was not built".to_string())?;
            query_url(http, url, query).await?
        }
    };
    parse_response(response)
}

async fn query_proxy(
    client: &Client,
    namespace: &str,
    name: &str,
    port: u16,
    query: &str,
) -> Result<PrometheusResponse, String> {
    let path = format!(
        "/api/v1/namespaces/{namespace}/services/http:{name}:{port}/proxy/api/v1/query?query={}",
        encode_query(query)
    );
    let request = Request::get(path)
        .body(Vec::new())
        .map_err(|error| format!("Could not build Prometheus request: {error}"))?;
    client
        .request::<PrometheusResponse>(request)
        .await
        .map_err(|error| {
            format!("Prometheus query failed against {namespace}/{name}:{port}: {error}")
        })
}

async fn query_url(
    client: &reqwest::Client,
    base: &str,
    query: &str,
) -> Result<PrometheusResponse, String> {
    let url = format!("{}/api/v1/query", base.trim_end_matches('/'));
    let response = client
        .get(&url)
        .query(&[("query", query)])
        .send()
        .await
        .map_err(|error| format!("Metrics query failed against {url}: {error}"))?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        let detail = body.chars().take(240).collect::<String>();
        return Err(format!(
            "Metrics exporter {url} returned HTTP {status}: {detail}"
        ));
    }
    response
        .json::<PrometheusResponse>()
        .await
        .map_err(|error| format!("Could not decode metrics response from {url}: {error}"))
}

fn parse_response(response: PrometheusResponse) -> Result<Vec<MetricRow>, String> {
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
            let value = row.value.1.parse::<f64>().ok()?;
            value.is_finite().then_some(MetricRow {
                labels: row.metric,
                value,
            })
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

    #[test]
    fn parses_auto_url_and_service_sources() {
        assert_eq!(parse_source(""), Ok(MetricsSource::Auto));
        assert_eq!(parse_source("  "), Ok(MetricsSource::Auto));
        assert_eq!(
            parse_source(" https://metrics.example.com/prometheus/ "),
            Ok(MetricsSource::Url(
                "https://metrics.example.com/prometheus".to_string()
            ))
        );
        assert_eq!(
            parse_source("monitoring/prometheus:9090"),
            Ok(MetricsSource::Service {
                namespace: "monitoring".to_string(),
                name: "prometheus".to_string(),
                port: 9090,
            })
        );
        assert_eq!(
            parse_source("istio-system/prometheus"),
            Ok(MetricsSource::Service {
                namespace: "istio-system".to_string(),
                name: "prometheus".to_string(),
                port: 9090,
            })
        );
    }

    #[test]
    fn rejects_invalid_exporter_sources() {
        assert!(parse_source("prometheus").is_err());
        assert!(parse_source("monitoring/prometheus:nope").is_err());
        assert!(parse_source("monitoring/prometheus:0").is_err());
        assert!(parse_source("monitoring/").is_err());
        assert!(parse_source("https://").is_err());
        assert!(parse_source("https://bad host").is_err());
        assert!(matches!(
            parse_source("HTTPS://metrics.example.com"),
            Ok(MetricsSource::Url(_))
        ));
    }

    #[test]
    fn parses_successful_and_failed_responses() {
        let rows = parse_response(PrometheusResponse {
            status: Some("success".to_string()),
            data: Some(PrometheusData {
                result: vec![PrometheusResult {
                    metric: BTreeMap::from([
                        (
                            "source_workload_namespace".to_string(),
                            "client".to_string(),
                        ),
                        (
                            "destination_workload_namespace".to_string(),
                            "server".to_string(),
                        ),
                    ]),
                    value: (1.0, "12.5".to_string()),
                }],
            }),
            error: None,
        })
        .expect("rows");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].value, 12.5);
        assert_eq!(rows[0].label("source_workload_namespace"), "client");
        assert_eq!(rows[0].label("destination_workload_namespace"), "server");

        let failed = parse_response(PrometheusResponse {
            status: Some("error".to_string()),
            data: None,
            error: Some("bad query".to_string()),
        });
        assert_eq!(failed, Err("bad query".to_string()));
    }

    #[tokio::test]
    async fn queries_a_direct_prometheus_url() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut request = [0_u8; 2048];
            let _ = socket.read(&mut request).await.expect("read request");
            let body = r#"{"status":"success","data":{"result":[{"metric":{"source_workload_namespace":"client","destination_workload_namespace":"server"},"value":[1750000000,"2.5"]}]}}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write response");
            socket.shutdown().await.expect("shutdown");
        });

        let client = reqwest::Client::new();
        let response = query_url(&client, &format!("http://{address}/prometheus"), "up")
            .await
            .expect("query");
        let rows = parse_response(response).expect("rows");
        server.await.expect("server task");

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].value, 2.5);
        assert_eq!(rows[0].label("source_workload_namespace"), "client");
    }
}
