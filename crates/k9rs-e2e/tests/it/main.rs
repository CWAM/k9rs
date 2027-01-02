//! Integration tests of `k9rs-e2e`, linked into one test binary.

mod app;
mod bench;
mod compare;
mod crd;
mod headless;
mod pods;
mod pty_basic;
mod pty_config;
mod pty_describe;
mod pty_exec;
mod pty_helm_xray_diff;
mod pty_k9s_keys;
mod pty_keys;
mod pty_live;
mod pty_logs;
mod pty_mixed;
mod pty_pf;
mod pty_rbac_views;
mod pty_related;
mod pty_tabs;
mod pty_views;
mod pty_workflows;
mod rbac;
mod scale;
mod util;
