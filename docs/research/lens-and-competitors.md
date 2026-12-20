# Kubernetes UI tools: Lens and competitors, feature research for k9rs

Research date: 2026-12-20. Sources were fetched during this session; the snapshot date of each page is noted where the tool reported one. Where a fact could not be verified, it is marked **?** or "not verified". k9s cells in the matrix come mostly from my own knowledge of k9s, except where the k9s README was fetched (noted below).

---

## 1. Tool-by-tool summary

### 1.1 Lens (Lens Desktop / Lens Kubernetes IDE, Mirantis)

- **What it is:** A desktop Kubernetes IDE. The commercial product is Lens Desktop, developed by Mirantis.
- **Status 2026:** Very active. Release 2026.3 (March 17, 2026) added the built-in MCP server and Prism Agent terminal skill. Release 2026.5 added Gateway API and admission policy views and a premium trial dashboard. Sources: [Mirantis 2026.3](https://www.mirantis.com/blog/major-updates-to-lens-kubernetes-ide-release-2026-3/), [Lens 2026.5 release notes](https://docs.lenshq.io/release-notes/lens-k8s-ide/lens-2026-5-181248/).
- **License / pricing:** Commercial, with a free Personal tier. Plus is $25/month on annual billing ($30 monthly). Enterprise is $50/seat/month on annual billing ($60 monthly). The Pro price is not published; it is "Buy Now / Contact Sales". Organizations with over $10M annual revenue or funding need a paid plan, apart from a 30-day evaluation. Source: [lenshq.io/pricing](https://lenshq.io/pricing).
- **Standout features:**
  - **Free Personal tier includes** multi-cluster management, resource visualization, metrics, real-time logs, a smart terminal, Helm chart management, port forwarding, and a resource editor. Source: [lenshq.io/pricing](https://lenshq.io/pricing).
  - **Built-in metrics:** Lens can run a bundled Prometheus instance or connect to an existing one. Metrics are scoped to what the user's RBAC allows, and cluster metrics appear on the cluster dashboard. Source: [Mirantis, how Lens extends Kubernetes](https://www.mirantis.com/blog/how-lens-extends-kubernetes-to-help-you-work-smarter).
  - **Helm:** Chart search, values review before install, and a Releases pane for managing installed releases. The Bitnami repo is enabled by default. Source: same as above.
  - **Built-in MCP server (March 2026):** Exposes clusters already in Lens to AI coding assistants such as Claude Code, Claude Desktop, GitHub Copilot, and OpenAI Codex, without kubeconfig files. Credentials stay on the desktop. Sources: [Mirantis 2026.3](https://www.mirantis.com/blog/major-updates-to-lens-kubernetes-ide-release-2026-3/), [Mirantis press release](https://www.mirantis.com/company/press-center/company-news/lens-launches-built-in-mcp-server-connecting-ai-coding-assistants-to-kubernetes/).
  - **Lens Prism (AI):** Explains resources, events, metrics, and logs, and suggests fixes. Works within Kubernetes RBAC and supports OpenAI-compatible LLMs, including local endpoints. Agent mode has a Terminal Skill that runs local shell commands under the Lens user account. Sources: [Mirantis, premium features](https://www.mirantis.com/blog/lens-premium-features/), [Mirantis 2026.3](https://www.mirantis.com/blog/major-updates-to-lens-kubernetes-ide-release-2026-3/).
  - **Security Center:** Trivy Operator-based vulnerability scanning, configuration checks, RBAC risk flagging, and CSV export. Source: [Mirantis, premium features](https://www.mirantis.com/blog/lens-premium-features/).
  - **Gateway API (2026.5):** Ten resource kinds, including Gateway, HTTPRoute, GRPCRoute, and ReferenceGrant. Each has a typed detail panel, and Services get a Routes tab. Source: [Lens 2026.5 release notes](https://docs.lenshq.io/release-notes/lens-k8s-ide/lens-2026-5-181248/).
  - **Admission policies (2026.5):** Views for ValidatingAdmissionPolicy and MutatingAdmissionPolicy (and their bindings), with CEL syntax highlighting. Source: same.
  - **GitOps:** Flux and Argo CD (Plus tier). Source: [lenshq.io/pricing](https://lenshq.io/pricing).
  - **Extensions:** Installed from npm-style package names. Examples include Kubecost, Kubescape, Starboard, and Resource Map. Extensions are Plus tier. Source: [Mirantis, how Lens extends Kubernetes](https://www.mirantis.com/blog/how-lens-extends-kubernetes-to-help-you-work-smarter).
  - **Hotbar:** Pin favourite clusters for fast switching. Tier conflict: the pricing page lists it under Plus, but the Hotbar blog says Pro and Enterprise. See section 5.
  - **Multi-cloud discovery:** Agentless auto-discovery of EKS and AKS clusters, respecting IAM and RBAC. GKE was "coming soon" at the time of the source.
  - **Teamwork / Cluster Connect (Pro/Enterprise):** Secure cluster sharing through encrypted tunnels, with no inbound ports or VPN. Source: [Mirantis, premium features](https://www.mirantis.com/blog/lens-premium-features/).
  - **Enterprise:** SAML and OIDC SSO, SCIM provisioning, air-gapped mode, and audit logs. Source: [lenshq.io/pricing](https://lenshq.io/pricing).
  - **Experimental (Preferences → Experimental):** A URL/location bar for navigating to any resource and sharing direct links, a Theme Tweaker, and an Azure Prism provider fix. Source: [Mirantis, experimental features](https://www.mirantis.com/blog/lens-experimental-features/).

### 1.2 Freelens (open-source fork of Open Lens)

- **What it is:** A free, open-source Kubernetes management app for macOS, Windows, and Linux. It is a fork of Open Lens, the open-source core of Lens Desktop.
- **Status 2026:** Active. About 5.9k stars and 156 open issues. The latest release version and date were not shown on the fetched page. Source: [github.com/freelensapp/freelens](https://github.com/freelensapp/freelens).
- **License:** MIT.
- **Governance:** A core team (founder Roberto Bandini, plus maintainers) and a Release Engineering Team. Source: same.
- **Standout features:**
  - Extensions API, with many Open Lens extensions already ported. A Claude Code plugin helps build extensions and port v1 extensions to the v2 API. Source: [github.com/freelensapp/freelens](https://github.com/freelensapp/freelens).
  - Secret storage for extensions via GNOME Keyring, KWallet, or other Secret Service providers. Source: same.
  - Integrated terminal, with WSL support on Windows. Source: same.
  - Installers via Homebrew, WinGet, Scoop, Flatpak, Snap, APT, AUR, and AppImage. Source: same.

### 1.3 Headlamp (Kubernetes SIG UI)

- **What it is:** A vendor-neutral Kubernetes web UI. It runs in-cluster or as a local desktop app. The repo is under kubernetes-sigs and moved under Kubernetes SIG UI.
- **Status 2026:** Active. About 7.5k stars and 797 open issues. Plugin posts in 2026 include Cluster API (June 25), Kubeflow (July 13), plus Knative and Volcano. Sources: [headlamp repo](https://github.com/kubernetes-sigs/headlamp), [Cluster API plugin](https://kubernetes.io/blog/2026/06/25/headlamp-cluster-api-plugin/), [Kubeflow plugin](https://kubernetes.io/blog/2026/07/13/introducing-headlamp-plugin-for-kubeflow/).
- **License:** Apache 2.0.
- **Standout features:**
  - Multi-cluster support, plus logs, exec, and a resource editor. Source: [github.com/kubernetes-sigs/headlamp](https://github.com/kubernetes-sigs/headlamp).
  - UI controls reflect user roles, hiding actions the user is not allowed to take. Cancellable create, update, and delete operations. Source: same.
  - Extensible through plugins, distributed via Artifact Hub. Source: same.
  - **AI Assistant plugin (August 2025):** Answers questions in the context of the page the user is viewing. Can take actions such as restarting a deployment, but only with the user's permission. Source: [Introducing Headlamp AI Assistant](https://kubernetes.io/blog/2025/08/07/introducing-headlamp-ai-assistant).
  - **Dashboard successor:** The Kubernetes Dashboard repo was archived on January 21, 2026, and Headlamp is the recommended replacement. Source: [kubernetes/dashboard](https://github.com/kubernetes/dashboard).

### 1.4 kdash (Rust TUI)

- **What it is:** A terminal dashboard for Kubernetes, written in Rust.
- **Status 2026:** Maintained, with CI and CD badges and a stated "What's new in 2.0" section. The fetched page showed no release date and no last-commit date. Source: [github.com/kdash-rs/kdash](https://github.com/kdash-rs/kdash).
- **License:** MIT, with a "used for Good, not Evil" terms section on the same page that is not part of the MIT license.
- **Crates / architecture (from the "Libraries used" list):** ratatui (TUI rendering), crossterm (terminal backend), clap (CLI), tokio (async), kube-rs (Kubernetes client), serde, duct.rs (process execution), kubectl-view-allocations, and copypasta (clipboard). Source: same.
- **Standout features:**
  - Live polling at a configurable interval. Describe and YAML views. Streaming container logs with timestamps and line wrap. Shell into containers, plus port-forwarding. Source: same.
  - Resource actions with confirmation prompts: delete, edit, rollout restart, scale, cordon, and CronJob suspend/trigger. Source: same.
  - Resource metrics and utilization, which require metrics-server. Source: same.
  - Themes (Catppuccin, Gruvbox, Solarized, Mono) and configurable keybindings. Source: same.

### 1.5 kubetui (Rust TUI)

- **What it is:** A terminal UI for monitoring Kubernetes resources, written in Rust.
- **Status 2026:** Dated activity was not visible on the fetched page. It has about 2,904 commits and 10 open issues. The crate listing on docs.rs shows version 1.10.2. Sources: [github.com/sarub0b0/kubetui](https://github.com/sarub0b0/kubetui), [docs.rs/crate/kubetui/1.10.2](https://docs.rs/crate/kubetui/1.10.2).
- **License:** MIT. Built on ratatui.
- **Standout features:**
  - Views for pods with container logs, nodes, ConfigMaps and Secrets (base64 decoding), network resources including Gateway API, and events. Any resource kind can be shown as a list or raw YAML. Source: [github.com/sarub0b0/kubetui](https://github.com/sarub0b0/kubetui).
  - **Log Query:** Filters logs by regex, label and field selectors, and resource targets such as `deployment/<name>`. Supports jq and JMESPath expressions, with a buffer limit. Source: same.
  - **Multi-pane:** The split can be toggled between vertical and horizontal at runtime (`Shift+s`), or set at startup. Source: same.
  - **Multi-namespace:** The `-n` flag accepts several namespaces, `-A` selects all, and `N` opens a selection dialog. Source: same.

### 1.6 Aptakube (commercial desktop client)

- **What it is:** A native desktop Kubernetes GUI for macOS, Windows, and Linux, built with Rust and Tauri rather than Electron. Source: [aptakube.com](https://aptakube.com).
- **Status 2026:** Active. v1.23.0 added a Files tab and Workspaces. v1.23.1 added file following, multi-select, and Windows ARM64. Source: same.
- **License / pricing:** Commercial. Free on clusters up to 5 nodes, with every feature included. Larger clusters need a paid licence. The license terms were not verified. Source: same.
- **Standout features:**
  - Multi-cluster: select several contexts, and their resources merge into one live view. Source: same.
  - Resource diff tool for comparing resources across clusters or namespaces. Source: same.
  - Quick actions from a right-click menu: scale, restart, delete, shell, and port-forward. Port-forwards can be saved. Sources: same.
  - Helm: browse releases with values and history, then upgrade or roll back. Source: same.
  - GitOps: Argo CD Applications and Flux Kustomizations and HelmReleases, with sync and health status. Source: same.
  - Health page (added in v1.22.2), Gateway API views, Karpenter NodePools and NodeClaims, and a ⌘K command palette. Source: same.
  - CPU and memory per pod and node, shown next to requests and limits. Works with metrics-server and Prometheus. Source: same.
  - The site does not mention AI features or MCP support. Source: same.

### 1.7 Seabird (GNOME desktop)

- **What it is:** A native Kubernetes desktop IDE for GNOME, described as a "Native Kubernetes desktop IDE". Source: [github.com/getseabird/seabird](https://github.com/getseabird/seabird).
- **Status 2026:** Public and maintained, with about 1.4k stars and 18 open issues. No release date was shown on the fetched page.
- **License:** MPL-2.0 per the page. The README also says "paid software with an unlimited free trial", which the page does not reconcile with MPL. See section 5.
- **Stack:** Go, with GTK4, libadwaita, and GtkSourceView 5. VTE provides the terminal. Source: same.
- **Standout features:** A terminal, monitoring through logs and metrics, and a resource editor with the API reference built in. Available on Flathub. Source: same.

### 1.8 Monokle (Kubeshop)

- **What it is:** Open-source tools for creating and maintaining Kubernetes configurations, not a cluster dashboard. Source: [github.com/kubeshop/monokle](https://github.com/kubeshop/monokle).
- **Status 2026:** **Inactive.** The README says "we are not able to maintain or evolve Monokle at this time". Maintainers will still help with contributions to outstanding issues. Source: same.
- **License:** MIT.
- **Standout features:** Real-time manifest validation against schemas, including installed CRDs. OPA policy validation. Preview and debug of Kustomize and Helm output. Live cluster diff with apply or pull-request options. Source: same.

### 1.9 Radar (Skyhook)

- **What it is:** A newer Kubernetes interface that positions itself against OpenLens and Freelens. Source (secondary, a DEV.to article): [Radar vs OpenLens/Freelens](https://dev.to/alexandrev/radar-a-new-kubernetes-ide-worth-knowing-about-vs-openlens-freelens-4bma).
- **License:** Radar OSS is Apache 2.0. Radar Cloud is proprietary and hosted.
- **Standout features (per the article):**
  - A single ~30MB Go binary, runnable as a desktop app or deployed in-cluster via Helm. Source: same.
  - Live topology view of services, ingresses, and dependencies. Event retention beyond the cluster default of about an hour (30 days on Cloud). Source: same.
  - Native Argo CD and Flux sync and drift status. Helm release history with revision diffs and rollbacks. Source: same.
  - Container image filesystem browsing. A 30-check cluster audit. An MCP server for AI assistants. Source: same.
  - Cloud only: multi-cluster fleet view, SSO/SCIM, and shareable incident URLs, at $99 per cluster per month. Source: same.
  - The article says Radar has no plugin system, which OpenLens and Freelens do have. Source: same.

### 1.10 Kubernetes Dashboard (archived)

- **Status:** Archived. The repo was archived on January 21, 2026, and is read-only. The notice says it is "no longer maintained due to lack of active maintainers and contributors". Source: [github.com/kubernetes/dashboard](https://github.com/kubernetes/dashboard).
- **License:** Apache 2.0. Headlamp is the recommended successor. Source: same.

### 1.11 k9s (baseline, for comparison)

- **What it is:** The Go TUI that k9rs rewrites.
- **Status / license:** Apache-2.0, about 35k stars. The README mentioned v0.50.8 in a config comment, but no release date was shown on the fetched page. Source: [github.com/derailed/k9s](https://github.com/derailed/k9s).
- **Features from the README:** Views by alias and short name, with regex, label-selector, and fuzzy filters. Xray (`:xray`) for resource relationships. Pulses (`:pulses`). Popeye cluster sanitizer (`:popeye`). Plugins bound to shortcuts, scoped to views, with up to 5 inputs. YAML-based skins that can differ per context. Custom aliases (`aliases.yaml`) and hotkeys (`hotkeys.yaml`). HTTP benchmarks via hey. Port-forwarding, feature-gated node shell, custom columns, a read-only mode, and sample read-only RBAC manifests. Source: same.

### 1.12 Krew / CLI plugins that could be built in

- **stern** (Apache-2.0, about 4.9k stars): Tails logs from multiple pods and containers at once. Regex or resource selection (e.g. `deployment/nginx`), auto-tailing of new pods, colour-coding, include/exclude filters, Go templates, and JSON output. It is a fork of the discontinued wercker/stern. Source: [github.com/stern/stern](https://github.com/stern/stern).
- **kubectx / kubens** (Apache-2.0, about 20k stars): Fast context and namespace switching, with fzf-based fuzzy selection and shell completion. Maintenance dates were not shown on the page. Source: [github.com/ahmetb/kubectx](https://github.com/ahmetb/kubectx).
- **kubectl-tree** (Apache 2.0, about 3.5k stars): Shows ownership relationships between objects as a tree, based on owner references, with namespace, label, and API-group filters. Maintenance dates were not shown. Source: [github.com/ahmetb/kubectl-tree](https://github.com/ahmetb/kubectl-tree).
- **kube-capacity** (Apache 2.0, about 2.7k stars; run via krew as `kubectl resource-capacity`): Per-node CPU and memory requests, limits, and utilization. Pod and container detail, taint filtering, and table, JSON, YAML, CSV, or TSV output. Source: [github.com/robscott/kube-capacity](https://github.com/robscott/kube-capacity).
- **kubectl-neat:** Not verified. The fetch was rate-limited and I did not retry it.

---

## 2. Feature matrix

Legend: ✅ supported; ❌ not supported; **partial** = limited or only in some tiers/contexts; **?** = not verified from sources, or from memory only.

Columns: **k9s** (README or memory, see note above) · **Lens** · **Freelens** (Lens core, MIT) · **Headlamp** · **kdash** · **kubetui** · **Aptakube** · **Radar** (OSS plus Cloud).

| # | Feature | k9s | Lens | Freelens | Headlamp | kdash | kubetui | Aptakube | Radar |
|---|---|---|---|---|---|---|---|---|---|
| 1 | Multi-cluster switching | ✅ | ✅ | ✅ | ✅ | ? | ✅ | ✅ | partial (Cloud fleet) |
| 2 | Merged live view across clusters | ❌? | ? | ? | ? | ? | ? | ✅ | partial (Cloud fleet) |
| 3 | Browse any resource kind | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ? |
| 4 | CRD browsing | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | partial | ? |
| 5 | YAML view | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ? |
| 6 | YAML edit | ✅ | ✅ | ✅ | ✅ | ✅ | ? | ✅ | ? |
| 7 | Describe / detail panel | ✅ | ✅ | ✅ | ✅ | ✅ | ? | ? | ? |
| 8 | Live log streaming | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ? |
| 9 | Aggregated multi-pod log tailing | partial (logs of a workload's pods) | ? | ? | ? | ❌? | ✅ | ✅ | ? |
| 10 | Log filtering (regex / jq / JMESPath) | ✅? | ? | ? | ? | ? | ✅ | ? | ? |
| 11 | Exec shell into container | ✅ | ✅ | ✅ | ✅ | ✅ | ? | ✅ | ? |
| 12 | Port-forwarding | ✅ | ✅ | ✅ | ? | ✅ | ? | ✅ (saved) | ? |
| 13 | Local integrated terminal | ❌ | ✅ | ✅ | ? | ❌ | ❌ | ? | ? |
| 14 | Resource metrics (CPU/mem) | ✅ | ✅ | ✅ | ? | ✅ | ? | ✅ | ? |
| 15 | Built-in Prometheus / metric charts | ? | ✅ | ✅ | ? | ❌ | ❌ | partial (uses Prometheus) | ? |
| 16 | Requests/limits vs. usage | ? | ? | ? | ? | ? | ? | ✅ | ? |
| 17 | Helm releases management | ✅ (charts, history, values, rollback) | ✅ | ✅ | ? | ❌? | ❌? | ✅ (upgrade/rollback) | ✅ (history/rollback) |
| 18 | GitOps status (Argo CD / Flux) | ? | ✅ (Plus) | ? | ? | ❌ | ❌ | ✅ | ✅ |
| 19 | Events view | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ? | ✅ |
| 20 | Event retention beyond cluster default | ❌ | ? | ? | ? | ❌ | ❌ | ? | ✅ (article) |
| 21 | Topology / ownership graph | partial (Xray) | partial (Resource Map ext.) | ? | ? | ❌ | ❌ | ? | ✅ |
| 22 | Cluster health dashboard | ✅ (Pulses) | ✅ (overview) | ✅ | ? | ? | ? | ✅ (Health page) | ? |
| 23 | Vulnerability scanning | ✅ (image scans via grype) | ✅ (Security Center) | partial (via Kubescape ext.) | ❌? | ❌ | ❌ | ? | ? |
| 24 | Config audit / linting | ✅ (Popeye) | partial (Security Center) | partial | ? | ❌ | ❌ | ? | ✅ (30 checks) |
| 25 | Load-test benchmarks | ✅ | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ |
| 26 | Plugin / extension system | partial (shortcut plugins) | ✅ (Plus) | ✅ | ✅ | ❌ | ❌ | ? | ❌ (article) |
| 27 | Themes | ✅ (skins) | partial (Theme Tweaker, experimental) | ? | ? | ✅ | ? | ? | ? |
| 28 | Custom keybindings / aliases | ✅ | ? | ? | ? | ✅ | ? | partial (⌘K) | ? |
| 29 | Command palette / quick jump | ✅ (`:` bar) | partial (URL bar, experimental) | ? | ? | ? | ✅ (`f` resource select) | ✅ (⌘K) | ? |
| 30 | Read-only mode | ✅ | ? | ? | ✅ (UI hides disallowed actions) | ? | ? | ? | ? |
| 31 | RBAC-aware UI | partial (sample RBAC files) | ✅ | ✅ | ✅ | ? | ? | ? | ? |
| 32 | SSO / OIDC login | ❌ (kubeconfig) | ✅ (Enterprise) | ? | ? | ❌? | ? | ? | ✅ (Cloud) |
| 33 | AI assistant in-app | ❌ | ✅ (Prism) | ? | ✅ (AI Assistant plugin) | ❌ | ❌ | ❌ (not on site) | ? |
| 34 | MCP server for AI tools | ❌ | ✅ (built-in, Mar 2026) | ? | ? | ❌ | ❌ | ❌ | ✅ |
| 35 | Gateway API views | ? | ✅ (10 kinds, 2026.5) | ? | ? | ? | ✅ | ✅ | ? |
| 36 | Admission policy views | ? | ✅ (2026.5) | ? | ? | ? | ? | ? | ? |
| 37 | Pinned-cluster hotbar | ❌ | ✅ (tier conflict) | ? | ? | ❌ | ❌ | ? | ❌ |
| 38 | Resource diff across clusters | ? | ? | ? | ? | ? | ? | ✅ | ? |
| 39 | Open-source licence | ✅ Apache-2.0 | ❌ (commercial core; free tier) | ✅ MIT | ✅ Apache-2.0 | ✅ MIT | ✅ MIT | ❌ (commercial) | partial (OSS + Cloud) |
| 40 | Interface type | TUI | Desktop | Desktop | Web / desktop | TUI | TUI | Desktop (Tauri) | Binary (web / desktop) |

Notes on the matrix:
- Row 2 k9s: k9s switches contexts but does not, to my knowledge, merge resources from several clusters into one view.
- Row 33: Radar's MCP server (row 34) is not an in-app assistant, so it is marked separately.
- Row 37: Lens's Hotbar tier is in conflict between two Mirantis pages. The ✅ reflects the feature's existence only.

---

## 3. Features k9rs should borrow

Ranked roughly by value to a TUI user. Feasibility is for a Rust terminal app using ratatui/crossterm, as in kdash and kubetui.

1. **Helm release management (install, history, values diff, rollback).** Lens, Aptakube, and Radar all do it, and k9s and the Rust TUIs mostly do not. *TUI feasibility: high.* Releases and revision history are tables; values and revision diffs can be shown as coloured text, like `diff`.

2. **Aggregated multi-pod log tailing, with label, resource-target, and regex selectors.** kubetui has this, Aptakube has aggregated logs, and stern does it on the CLI. *TUI feasibility: high.* This is the core of a terminal log view. Adding jq/JMESPath filtering is optional and cheap to add.

3. **Merged live view across contexts, with a cluster column.** Aptakube merges several contexts into one view. *TUI feasibility: medium to high.* Each context needs its own watcher, merged into one table with a cluster column. This is the main architectural change for k9rs.

4. **Resource diff across clusters or namespaces.** Aptakube has a diff tool. *TUI feasibility: high.* Show side-by-side or unified coloured text, as `diff` and `delta` do.

5. **Ownership / topology tree.** kubectl-tree, Radar's topology view, and Lens's Resource Map extension all show relationships. *TUI feasibility: high.* k9s Xray already has a version of this, so k9rs can extend it with owner-reference trees. A full graph is harder, but a tree is enough.

6. **Requests/limits vs. usage capacity view.** kube-capacity and Aptakube show this. *TUI feasibility: high.* Use unicode block bars or sparklines for utilisation percentage.

7. **Metric charts with braille or unicode sparklines.** Lens has built-in charts, and Aptakube shows CPU and memory against requests and limits. *TUI feasibility: high.* ratatui's Sparkline and Chart widgets can draw this. Braille gives roughly 2×4 dots per cell, so trends are readable. Lens's bundled Prometheus is not needed for basic charts: metrics-server data is enough, with Prometheus as an optional backend.

8. **Read-only mode plus RBAC-aware actions.** Headlamp hides actions the user cannot take, and k9s has read-only mode and sample RBAC files. *TUI feasibility: high.* Use SelfSubjectAccessReview to grey out actions the user cannot perform, and show a read-only badge.

9. **Port-forward manager with saved forwards that follow pods.** Aptakube saves forwards and follows new pods. *TUI feasibility: high.* A panel listing active forwards, with reconnect and save-to-config.

10. **GitOps status (Argo CD and Flux sync, health, and drift).** Aptakube, Lens (Plus), and Radar do this. *TUI feasibility: high.* This is table-and-status-column work over CRDs.

11. **Security and configuration audit.** Lens Security Center uses Trivy Operator. Radar has a 30-check audit, and k9s has Popeye. *TUI feasibility: medium.* Reading Trivy or Kubescape CRDs is cheap. Running the scanner in-process is not, so start with reading existing reports.

12. **Gateway API and admission-policy views.** Lens 2026.5 added both, and Aptakube and kubetui have Gateway API views. *TUI feasibility: high.* These are CRD-aware detail views, and the detail-panel layout is reusable.

13. **Command palette (⌘K-style) and quick jumps.** Aptakube has ⌘K, and Lens has an experimental URL bar for navigating to any resource. *TUI feasibility: high.* A fuzzy palette over resource kinds, contexts, and actions is a natural extension of k9s's `:` bar.

14. **Pinned-cluster hotbar.** Lens pins favourite clusters for fast switching. *TUI feasibility: high.* Bind number keys to pinned contexts.

15. **MCP server exposing cluster context to AI tools.** Lens (built-in, March 2026) and Radar both ship one. *TUI feasibility: high, as a separate binary.* Keep it read-only by default, and reuse the same kubeconfig and RBAC checks as the TUI.

16. **Optional AI troubleshooting assistant (bring-your-own endpoint).** Lens Prism supports OpenAI-compatible endpoints, including local ones, and Headlamp's assistant can take actions only with user permission. *TUI feasibility: medium.* It is a text-and-chat panel. Make it opt-in, keep actions behind confirmation, and support local endpoints.

17. **Event retention beyond the cluster default.** Radar keeps events longer than the roughly one-hour cluster default. *TUI feasibility: medium.* A local SQLite store of recent events is practical. It needs a retention policy.

18. **Extension system.** Lens and Freelens have JS extensions, Headlamp has JS plugins, and k9s has shortcut plugins. Radar has none. *TUI feasibility: low to medium.* A Rust TUI cannot easily load JS, so options are WASM, Lua, or Rhai scripting, or keeping k9s-style shell plugins. Scope this carefully before committing.

19. **Resource actions with confirmation, and a right-click-style action menu.** kdash has scale, restart, cordon, and CronJob actions with confirmation. Aptakube has quick actions. *TUI feasibility: high.* A context action popup.

20. **In-pod file browser.** Aptakube added a Files tab with multi-select and file following. *TUI feasibility: medium.* It works with `kubectl exec` or tar streams.

### Out of scope for a TUI (or later)

- **Team sharing and tunnels** (Lens Teamwork / Cluster Connect), **SAML/OIDC SSO, SCIM, and air-gapped licensing** (Lens Enterprise). These are server-side or enterprise features, not terminal features.
- **Hosted fleet view and incident URLs** (Radar Cloud). This needs a server.
- **Cloud-provider cluster discovery** (Lens EKS/AKS). Possible via `aws eks` and `az aks` CLIs, but a later item.

---

## 4. Points of differentiation for k9rs

- **Rust TUI prior art is thin.** kdash and kubetui are the main examples, and both are single-cluster-oriented, with no plugin system. Neither has Helm management or a merged multi-cluster view. A k9rs that combines k9s's views with kubetui's log query and Aptakube's merged view would be a real gap-filler.
- **Read-only and RBAC awareness** are cheap to add and attractive to platform teams.
- **Terminal-native charts** can match much of Lens's metrics value without Prometheus.
- **Ship an MCP server** as a separate binary, to match Lens and Radar at low cost.

---

## 5. Conflicts and unverified items

- **Hotbar tier:** The lenshq.io pricing page lists Hotbar under Plus. The Mirantis Hotbar blog says Pro and Enterprise. The 2026.5 post lists Hotbar among five Premium-trial features. Verify on the Lens site before quoting a tier.
- **Security Center tier:** The pricing page lists it under Plus, while the Mirantis premium-features page places it in an Enterprise section without a tier. I used Plus per the pricing page.
- **Lens Pro price:** Not published.
- **Seabird licence:** The GitHub page says MPL-2.0, and the README says "paid software with an unlimited free trial". The licence may describe source access, not the product, but this is unresolved.
- **Freelens latest release:** Not shown on the fetched page.
- **Headlamp latest release:** The fetched page showed no release date.
- **Dates on Headlamp and Dashboard blog posts:** The Dashboard-to-Headlamp post has inconsistent published and modified metadata. Only the archive date (January 21, 2026, from the GitHub page) is used here.
- **kubetui and kdash activity:** Neither page showed a recent commit date, so "maintained" is inferred from badges and commit counts only.
- **kubectl-neat:** Not verified (rate-limited).
- **Radar features:** From a secondary DEV.to article, not the vendor's site.
- **k9s column:** Mostly from memory; rows 9, 17 and 23 were corrected afterwards against the k9s source (internal/view/helm_history.go, internal/vul, internal/view/img_scan.go). The README gave the feature list in section 1.11. Cells marked ? are guesses or unverified.

---

## 6. Sources

Lens / Mirantis
- Lens 2026.3 release (Mirantis blog): https://www.mirantis.com/blog/major-updates-to-lens-kubernetes-ide-release-2026-3/
- Lens Desktop 2026.5 (Mirantis blog): https://www.mirantis.com/blog/what-s-new-in-lens-desktop-2026-5/
- Lens 2026.5 release notes (docs): https://docs.lenshq.io/release-notes/lens-k8s-ide/lens-2026-5-181248/
- Lens built-in MCP server (press release): https://www.mirantis.com/company/press-center/company-news/lens-launches-built-in-mcp-server-connecting-ai-coding-assistants-to-kubernetes/
- Lens premium features (Mirantis blog): https://www.mirantis.com/blog/lens-premium-features/
- Lens pricing: https://lenshq.io/pricing
- How Lens extends Kubernetes (Mirantis blog): https://www.mirantis.com/blog/how-lens-extends-kubernetes-to-help-you-work-smarter
- Lens Hotbar is back (Mirantis blog): https://www.mirantis.com/blog/lens-hotbar-is-back/
- Lens experimental features (Mirantis blog): https://www.mirantis.com/blog/lens-experimental-features/

Freelens / Headlamp / Dashboard
- Freelens: https://github.com/freelensapp/freelens
- Headlamp: https://github.com/kubernetes-sigs/headlamp
- Headlamp in 2025 (Kubernetes blog): https://www.kubernetes.io/blog/2026/01/22/headlamp-in-2025-project-highlights/
- Introducing Headlamp AI Assistant: https://kubernetes.io/blog/2025/08/07/introducing-headlamp-ai-assistant
- Headlamp Cluster API plugin: https://kubernetes.io/blog/2026/06/25/headlamp-cluster-api-plugin/
- Headlamp Kubeflow plugin: https://kubernetes.io/blog/2026/07/13/introducing-headlamp-plugin-for-kubeflow/
- Dashboard to Headlamp (Kubernetes blog): https://kubernetes.io/blog/2026/06/01/dashboard-to-headlamp/
- Kubernetes Dashboard (archived): https://github.com/kubernetes/dashboard

Rust TUIs
- kdash: https://github.com/kdash-rs/kdash
- kubetui: https://github.com/sarub0b0/kubetui
- kubetui on docs.rs: https://docs.rs/crate/kubetui/1.10.2

Other tools
- Aptakube: https://aptakube.com
- Seabird: https://github.com/getseabird/seabird
- Monokle: https://github.com/kubeshop/monokle
- Radar vs OpenLens/Freelens (DEV.to): https://dev.to/alexandrev/radar-a-new-kubernetes-ide-worth-knowing-about-vs-openlens-freelens-4bma
- k9s: https://github.com/derailed/k9s
- stern: https://github.com/stern/stern
- kubectx / kubens: https://github.com/ahmetb/kubectx
- kubectl-tree: https://github.com/ahmetb/kubectl-tree
- kube-capacity: https://github.com/robscott/kube-capacity
