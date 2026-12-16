use std::collections::BTreeSet;

use crate::models::NamespaceScope;

/// How a store should keep its namespaces fresh.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreWatchPlan {
    /// One watch for the whole cluster.
    All,
    /// One watch per namespace.
    PerNamespace(Vec<String>),
}

/// Compute the shared watch plan for the active subscription scopes.
///
/// A cluster-wide watch is used whenever all namespaces are requested.
/// Permission is discovered at runtime by the store engine: a denied
/// cluster-wide watch falls back to polling (or per-namespace watches when
/// explicit namespace scopes exist), so no pre-flight capability check
/// belongs here.
pub fn watch_plan<I>(scopes: I) -> StoreWatchPlan
where
    I: IntoIterator<Item = NamespaceScope>,
{
    let mut namespaces = BTreeSet::new();
    let mut requested_all = false;

    for scope in scopes {
        match scope {
            NamespaceScope::All => requested_all = true,
            NamespaceScope::One(namespace) => {
                namespaces.insert(namespace);
            }
            NamespaceScope::Many(many) => {
                namespaces.extend(many);
            }
        }
    }

    if requested_all {
        return StoreWatchPlan::All;
    }

    StoreWatchPlan::PerNamespace(namespaces.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_namespaces_use_one_global_watch() {
        assert_eq!(watch_plan([NamespaceScope::All]), StoreWatchPlan::All);
    }

    #[test]
    fn namespace_scopes_are_deduplicated_and_sorted() {
        assert_eq!(
            watch_plan([
                NamespaceScope::One("ns-2".into()),
                NamespaceScope::One("ns-1".into()),
                NamespaceScope::One("ns-2".into()),
            ]),
            StoreWatchPlan::PerNamespace(vec!["ns-1".into(), "ns-2".into()])
        );
    }

    #[test]
    fn multi_namespace_scopes_watch_each_namespace() {
        assert_eq!(
            watch_plan([NamespaceScope::Many(vec!["ns-2".into(), "ns-1".into()])]),
            StoreWatchPlan::PerNamespace(vec!["ns-1".into(), "ns-2".into()])
        );
    }

    #[test]
    fn all_plus_namespace_still_uses_one_global_watch() {
        assert_eq!(
            watch_plan([NamespaceScope::All, NamespaceScope::One("ns-1".into()),]),
            StoreWatchPlan::All
        );
    }

    #[test]
    fn no_scopes_produce_an_empty_namespace_plan() {
        assert_eq!(watch_plan([]), StoreWatchPlan::PerNamespace(Vec::new()));
    }
}
