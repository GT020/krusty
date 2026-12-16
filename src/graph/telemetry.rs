//! Conversion of raw Prometheus label rows into observed traffic flows.

use std::collections::BTreeMap;

use super::model::{Protocol, ResponseClass};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MetricRow {
    pub labels: BTreeMap<String, String>,
    pub value: f64,
}

impl MetricRow {
    pub fn label(&self, key: &str) -> &str {
        self.labels.get(key).map(String::as_str).unwrap_or_default()
    }
}

#[derive(Clone, Debug, Default)]
pub struct RawTelemetry {
    pub http: Vec<MetricRow>,
    pub tcp: Vec<MetricRow>,
    pub latency: Vec<MetricRow>,
    pub window: String,
}

impl RawTelemetry {
    pub fn is_empty(&self) -> bool {
        self.http.is_empty() && self.tcp.is_empty() && self.latency.is_empty()
    }

    pub fn merge(&mut self, other: Self) {
        self.http.extend(other.http);
        self.tcp.extend(other.tcp);
        self.latency.extend(other.latency);
        if self.window.is_empty() {
            self.window = other.window;
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FlowSample {
    pub source_namespace: String,
    pub source_workload: String,
    pub source_app: String,
    pub destination_namespace: String,
    pub destination_workload: String,
    pub destination_service: String,
    pub destination_app: String,
    pub protocol: Protocol,
    pub requests_per_sec: f64,
    pub errors_per_sec: f64,
    pub latency_p50_ms: Option<f64>,
    pub latency_p95_ms: Option<f64>,
    pub latency_p99_ms: Option<f64>,
    pub mtls_requests: f64,
    pub plaintext_requests: f64,
    pub responses: BTreeMap<ResponseClass, f64>,
}

impl FlowSample {
    pub fn error_ratio(&self) -> f64 {
        if self.requests_per_sec > 0.0 {
            (self.errors_per_sec / self.requests_per_sec).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    pub fn mtls_ratio(&self) -> Option<f32> {
        let secure = self.mtls_requests;
        let plaintext = self.plaintext_requests;
        let total = secure + plaintext;
        if total <= 0.0 {
            None
        } else {
            Some((secure / total).clamp(0.0, 1.0) as f32)
        }
    }
}

pub fn aggregate(raw: &RawTelemetry) -> Vec<FlowSample> {
    let mut flows: BTreeMap<FlowKey, FlowSample> = BTreeMap::new();

    for row in &raw.http {
        let Some(sample) = sample_from_row(row, Protocol::Http, true) else {
            continue;
        };
        merge(&mut flows, sample);
    }
    for row in &raw.tcp {
        let Some(sample) = sample_from_row(row, Protocol::Tcp, false) else {
            continue;
        };
        merge(&mut flows, sample);
    }
    for row in &raw.latency {
        let Some(sample) = sample_from_latency(row) else {
            continue;
        };
        let key = FlowKey::from_sample(&sample);
        if let Some(flow) = flows.get_mut(&key) {
            flow.latency_p95_ms = Some(
                flow.latency_p95_ms
                    .map_or(sample.latency_p95_ms.unwrap_or(0.0), |a| {
                        a.max(sample.latency_p95_ms.unwrap_or(0.0))
                    }),
            );
            if let Some(value) = sample.latency_p50_ms {
                flow.latency_p50_ms = Some(flow.latency_p50_ms.map_or(value, |a| a.max(value)));
            }
            if let Some(value) = sample.latency_p99_ms {
                flow.latency_p99_ms = Some(flow.latency_p99_ms.map_or(value, |a| a.max(value)));
            }
        }
    }

    let mut result = flows.into_values().collect::<Vec<_>>();
    result.sort_by(|left, right| {
        right
            .requests_per_sec
            .total_cmp(&left.requests_per_sec)
            .then_with(|| left.source_namespace.cmp(&right.source_namespace))
            .then_with(|| left.source_workload.cmp(&right.source_workload))
            .then_with(|| left.destination_namespace.cmp(&right.destination_namespace))
            .then_with(|| left.destination_workload.cmp(&right.destination_workload))
            .then_with(|| format!("{:?}", left.protocol).cmp(&format!("{:?}", right.protocol)))
    });
    result
}

fn sample_from_row(row: &MetricRow, protocol: Protocol, http: bool) -> Option<FlowSample> {
    let value = row.value;
    if !value.is_finite() || value <= 0.0 {
        return None;
    }

    let destination_service = row.label("destination_service").to_string();
    let mut destination_namespace = row.label("destination_workload_namespace").to_string();
    let mut destination_workload = row.label("destination_workload").to_string();
    let destination_app = row.label("destination_app").to_string();
    if destination_namespace.is_empty() {
        destination_namespace = row.label("destination_service_namespace").to_string();
    }
    if destination_namespace.is_empty() {
        destination_namespace = parse_service_namespace(&destination_service);
    }
    if destination_workload.is_empty() {
        destination_workload = destination_app.clone();
    }
    if destination_workload.is_empty() {
        destination_workload = service_short_name(&destination_service);
    }

    let mut source_namespace = row.label("source_workload_namespace").to_string();
    let mut source_workload = row.label("source_workload").to_string();
    let source_app = row.label("source_app").to_string();
    if source_namespace.is_empty() {
        source_namespace = row.label("source_service_namespace").to_string();
    }
    if source_workload.is_empty() {
        source_workload = source_app.clone();
    }

    if source_namespace.is_empty()
        || destination_namespace.is_empty()
        || source_workload.is_empty()
        || destination_workload.is_empty()
    {
        return None;
    }

    let request_protocol = row.label("request_protocol");
    let protocol = if protocol == Protocol::Tcp {
        Protocol::Tcp
    } else if request_protocol.eq_ignore_ascii_case("grpc")
        || !row.label("grpc_response_status").is_empty()
    {
        Protocol::Grpc
    } else {
        Protocol::Http
    };

    let security = row.label("connection_security_policy");
    let secure = security == "mutual_tls";
    let plain = security == "none" || (!secure && !security.is_empty());

    let response_code = row.label("response_code");
    let response_class = if http {
        classify_response(response_code, protocol)
    } else {
        ResponseClass::Other
    };
    let error = if http {
        matches!(
            response_class,
            ResponseClass::Server5xx | ResponseClass::GrpcError
        )
    } else {
        false
    };

    let mut responses = BTreeMap::new();
    responses.insert(response_class, value);

    Some(FlowSample {
        source_namespace,
        source_workload,
        source_app,
        destination_namespace,
        destination_workload,
        destination_service,
        destination_app,
        protocol,
        requests_per_sec: value,
        errors_per_sec: if error { value } else { 0.0 },
        latency_p50_ms: None,
        latency_p95_ms: None,
        latency_p99_ms: None,
        mtls_requests: if secure { value } else { 0.0 },
        plaintext_requests: if plain { value } else { 0.0 },
        responses,
    })
}

fn sample_from_latency(row: &MetricRow) -> Option<FlowSample> {
    let value = row.value;
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    let destination_service = row.label("destination_service").to_string();
    let mut destination_namespace = row.label("destination_workload_namespace").to_string();
    let mut destination_workload = row.label("destination_workload").to_string();
    let destination_app = row.label("destination_app").to_string();
    if destination_namespace.is_empty() {
        destination_namespace = row.label("destination_service_namespace").to_string();
    }
    if destination_namespace.is_empty() {
        destination_namespace = parse_service_namespace(&destination_service);
    }
    if destination_workload.is_empty() {
        destination_workload = destination_app.clone();
    }
    if destination_workload.is_empty() {
        destination_workload = service_short_name(&destination_service);
    }
    let quantile = row.label("quantile");
    let mut sample = FlowSample {
        source_namespace: row.label("source_workload_namespace").to_string(),
        source_workload: row.label("source_workload").to_string(),
        source_app: row.label("source_app").to_string(),
        destination_namespace,
        destination_workload,
        destination_service,
        destination_app,
        protocol: Protocol::Http,
        ..FlowSample::default()
    };
    if sample.source_workload.is_empty() {
        sample.source_workload = sample.source_app.clone();
    }
    if sample.source_namespace.is_empty()
        || sample.destination_namespace.is_empty()
        || sample.source_workload.is_empty()
        || sample.destination_workload.is_empty()
    {
        return None;
    }
    match quantile {
        "0.5" => sample.latency_p50_ms = Some(value),
        "0.99" => sample.latency_p99_ms = Some(value),
        _ => sample.latency_p95_ms = Some(value),
    }
    Some(sample)
}

fn merge(flows: &mut BTreeMap<FlowKey, FlowSample>, sample: FlowSample) {
    let key = FlowKey::from_sample(&sample);
    let entry = flows.entry(key).or_insert_with(|| FlowSample {
        source_namespace: sample.source_namespace.clone(),
        source_workload: sample.source_workload.clone(),
        source_app: sample.source_app.clone(),
        destination_namespace: sample.destination_namespace.clone(),
        destination_workload: sample.destination_workload.clone(),
        destination_service: sample.destination_service.clone(),
        destination_app: sample.destination_app.clone(),
        protocol: sample.protocol,
        ..FlowSample::default()
    });
    entry.requests_per_sec += sample.requests_per_sec;
    entry.errors_per_sec += sample.errors_per_sec;
    entry.mtls_requests += sample.mtls_requests;
    entry.plaintext_requests += sample.plaintext_requests;
    for (class, value) in sample.responses {
        *entry.responses.entry(class).or_default() += value;
    }
}

fn classify_response(code: &str, protocol: Protocol) -> ResponseClass {
    if protocol == Protocol::Grpc {
        if code.is_empty() || code == "0" || code.eq_ignore_ascii_case("OK") {
            return ResponseClass::Success2xx;
        }
        return ResponseClass::GrpcError;
    }
    match code.chars().next() {
        Some('2') => ResponseClass::Success2xx,
        Some('3') => ResponseClass::Redirect3xx,
        Some('4') => ResponseClass::Client4xx,
        Some('5') => ResponseClass::Server5xx,
        _ => ResponseClass::Other,
    }
}

pub fn service_short_name(service: &str) -> String {
    service
        .split('.')
        .next()
        .unwrap_or(service)
        .trim_end_matches('.')
        .to_string()
}

pub fn parse_service_namespace(service: &str) -> String {
    let mut parts = service.split('.');
    let _name = parts.next();
    parts.next().unwrap_or_default().to_string()
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct FlowKey {
    source_namespace: String,
    source_workload: String,
    destination_namespace: String,
    destination_workload: String,
    destination_service: String,
    protocol: Protocol,
}

impl FlowKey {
    fn from_sample(sample: &FlowSample) -> Self {
        Self {
            source_namespace: sample.source_namespace.clone(),
            source_workload: sample.source_workload.clone(),
            destination_namespace: sample.destination_namespace.clone(),
            destination_workload: sample.destination_workload.clone(),
            destination_service: sample.destination_service.clone(),
            protocol: sample.protocol,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(labels: &[(&str, &str)], value: f64) -> MetricRow {
        MetricRow {
            labels: labels
                .iter()
                .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
                .collect(),
            value,
        }
    }

    #[test]
    fn aggregates_http_rows_with_error_and_mtls() {
        let raw = RawTelemetry {
            http: vec![
                row(
                    &[
                        ("source_workload_namespace", "client"),
                        ("source_workload", "loadgenerator"),
                        ("destination_workload_namespace", "bookinfo"),
                        ("destination_workload", "productpage-v1"),
                        (
                            "destination_service",
                            "productpage.bookinfo.svc.cluster.local",
                        ),
                        ("response_code", "200"),
                        ("connection_security_policy", "mutual_tls"),
                    ],
                    10.0,
                ),
                row(
                    &[
                        ("source_workload_namespace", "client"),
                        ("source_workload", "loadgenerator"),
                        ("destination_workload_namespace", "bookinfo"),
                        ("destination_workload", "productpage-v1"),
                        (
                            "destination_service",
                            "productpage.bookinfo.svc.cluster.local",
                        ),
                        ("response_code", "503"),
                        ("connection_security_policy", "mutual_tls"),
                    ],
                    1.0,
                ),
            ],
            ..RawTelemetry::default()
        };
        let flows = aggregate(&raw);
        assert_eq!(flows.len(), 1);
        assert_eq!(flows[0].requests_per_sec, 11.0);
        assert_eq!(flows[0].errors_per_sec, 1.0);
        assert_eq!(flows[0].mtls_ratio(), Some(1.0));
        assert_eq!(flows[0].responses[&ResponseClass::Success2xx], 10.0);
        assert_eq!(flows[0].responses[&ResponseClass::Server5xx], 1.0);
    }

    #[test]
    fn parses_grpc_protocol_and_errors() {
        let raw = RawTelemetry {
            http: vec![row(
                &[
                    ("source_workload_namespace", "a"),
                    ("source_workload", "client"),
                    ("destination_workload_namespace", "b"),
                    ("destination_workload", "server"),
                    ("request_protocol", "grpc"),
                    ("response_code", "13"),
                ],
                2.0,
            )],
            ..RawTelemetry::default()
        };
        let flows = aggregate(&raw);
        assert_eq!(flows[0].protocol, Protocol::Grpc);
        assert_eq!(flows[0].errors_per_sec, 2.0);
    }

    #[test]
    fn skips_invalid_rates() {
        let raw = RawTelemetry {
            tcp: vec![
                row(
                    &[
                        ("source_workload_namespace", "a"),
                        ("source_workload", "client"),
                        ("destination_workload_namespace", "b"),
                        ("destination_workload", "server"),
                    ],
                    f64::NAN,
                ),
                row(
                    &[
                        ("source_workload_namespace", "a"),
                        ("source_workload", "client"),
                        ("destination_workload_namespace", "b"),
                        ("destination_workload", "server"),
                    ],
                    4.0,
                ),
            ],
            ..RawTelemetry::default()
        };
        let flows = aggregate(&raw);
        assert_eq!(flows.len(), 1);
        assert_eq!(flows[0].protocol, Protocol::Tcp);
        assert_eq!(flows[0].requests_per_sec, 4.0);
    }
}
