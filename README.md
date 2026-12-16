# krusty

A native Kubernetes desktop client written in Rust with [GPUI Kit](https://gpui-kit.com).

![krusty showing two side-by-side editor groups: Cluster Overview with Deployments and Pods tabs on the left, and a live Pods list on the right](assets/screenshot-split.png)

## What it does

krusty is a fast, native desktop UI for everyday Kubernetes work:

- Live list and watch views for Pods, Deployments, DaemonSets, Jobs, Services,
  Ingresses, ConfigMaps, Secrets, PersistentVolumes, PersistentVolumeClaims, and
  Nodes.
- Istio visibility for sidecar and ambient meshes: a mesh dashboard with control
  plane health, ztunnel and waypoint status, namespace enrollment, and every
  core Istio resource (VirtualServices, DestinationRules, Gateways,
  ServiceEntries, Sidecars, EnvoyFilters, WorkloadEntries, WorkloadGroups,
  AuthorizationPolicies, PeerAuthentications, RequestAuthentications, Telemetry,
  WasmPlugins, TrafficExtensions, ProxyConfigs, and IstioOperators).
- A namespace traffic graph on the Istio dashboard, driven by Prometheus. HTTP
  request rates and ztunnel L4 connection rates are drawn as cross-namespace
  flows, with ambient/sidecar enrollment and internal traffic shown per node.
  Large meshes use a horizontally and vertically scrollable radial tree: traffic
  sources sit on an inner ring and each source's destinations form a layered
  subtree, keeping graphs with 100+ namespaces readable. Click a namespace node
  to focus it: only its inbound and outbound flows stay highlighted, and all
  unrelated nodes and edges are dimmed. Trackpad pinch zooms at the pointer;
  Ctrl/Cmd + wheel is supported as a fallback, and two-finger scrolling pans the
  graph in both directions.
- Dedicated detail panes for every resource, including conditions, capacity,
  images, addresses, taints, labels, annotations, and the raw manifest.
- Live CPU and memory charts in node and pod details when
  [metrics-server](https://github.com/kubernetes-sigs/metrics-server) is
  available.
- Cluster context switching from the title bar with per-tab namespace filtering.
- Split the editor into two side-by-side groups, each with its own tabs and
  namespace filter, for live comparisons.
- Multiple kubeconfigs managed inside the app, including pasted credentials.
- Light, dark, and system themes.
- Responsive layouts that keep the list and detail panes side by side on wide
  windows and switch to a focused detail view on narrow ones.

## Getting started

You need a Rust toolchain that supports edition 2024 and a kubeconfig. The app
reads `$KUBECONFIG` or `~/.kube/config` on startup and can also store kubeconfigs
added inside the app.

```sh
cargo run --release
```

For iterative development with automatic rebuilds and restarts:

```sh
./scripts/dev.sh
```

### macOS via Homebrew

The [Homebrew tap](https://github.com/GT020/homebrew-krusty) builds krusty from
source on your Mac, which avoids Gatekeeper warnings for downloaded,
unnotarized binaries:

```sh
brew tap GT020/krusty
brew install krusty
open "$(brew --prefix krusty)/krusty.app"
```

The formula installs the `krusty` CLI binary in your `PATH` and a local
`krusty.app` bundle with the app icon. To build the latest `main` branch instead
of the latest release tag, use `brew install --HEAD krusty`.

On Linux, install the font and windowing development packages before building.
For Debian/Ubuntu:

```sh
sudo apt-get install build-essential pkg-config \
  libfontconfig1-dev libfreetype6-dev libwayland-dev \
  libx11-xcb-dev libxkbcommon-dev libxkbcommon-x11-dev \
  libxcb1-dev libxcb-render0-dev libxcb-shape0-dev \
  libxcb-xfixes0-dev libxcb-randr0-dev libxcb-composite0-dev \
  libxcb-damage0-dev libxcb-present-dev libxcb-xkb-dev
```

## Packaging

Release builds are produced by `.github/workflows/build.yml`:

- Linux x86_64 and arm64 binaries, packaged as `.tar.gz` archives.
- Flatpak bundles for x86_64 and arm64 from
  `packaging/flatpak/io.github.GT020.Krusty.yml`.
- A macOS arm64 DMG.

Pushing a `v*` tag builds all targets and attaches them to a GitHub release.

Local packaging helpers:

```sh
./scripts/package-linux.sh
./scripts/package-macos.sh
```

## License

krusty is licensed under the GNU General Public License v2.0 only. See
[LICENSE](LICENSE).
