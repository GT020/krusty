//! Istio mesh topology graph: domain model, builders, layout, viewport, and
//! spatial indexing. This module has no GPUI dependency.

pub mod builder;
pub mod geometry;
pub mod layout;
pub mod model;
pub mod spatial;
pub mod telemetry;
pub mod viewport;

pub use builder::{
    DestinationRuleInfo, GraphInputs, NamespaceInfo, ServiceInfo, SubsetInfo,
    VirtualDestinationInfo, VirtualRouteInfo, VirtualServiceInfo, WorkloadInfo, build_graph,
    mock_snapshot,
};
pub use geometry::{Rect, Vec2};
pub use layout::{EdgeGeometry, LayoutSnapshot, layout_graph};
pub use model::*;
pub use spatial::{HitTarget, hit_test};
pub use telemetry::{MetricRow, RawTelemetry};
pub use viewport::Viewport;
