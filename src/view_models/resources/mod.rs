//! ViewModels for Kubernetes resources.

pub mod deployments;
pub mod detail;
pub mod generic;
pub mod istio;
pub mod node;
pub mod overview;
pub mod pod;
pub mod table;

pub use generic::ResourceListViewModel;
pub use istio::{IstioOverviewViewModel, IstioTrafficViewModel};
pub use node::NodesViewModel;
pub use overview::{ClusterOverviewViewModel, OverviewNodeRow, OverviewPodIssueRow};
pub use pod::PodsViewModel;
