//! Import of the files k9s keeps per context.

use k9rs_config::import::{apply_import, discover, plan_import};
use k9rs_config::{Env, Os};

#[test]
fn the_companion_files_of_a_context_are_imported_next_to_its_config() {
    let home = tempfile::tempdir().unwrap();
    let ctx = home.path().join(".local/share/k9s/clusters/c/x");
    std::fs::create_dir_all(&ctx).unwrap();
    std::fs::write(ctx.join("config.yaml"), "k9s:\n  cluster: c\n").unwrap();
    std::fs::write(ctx.join("aliases.yaml"), "aliases:\n  a: v1/pods\n").unwrap();
    let env = Env::new(Os::Linux, home.path());
    let plan = plan_import(&discover(&env));
    let report = apply_import(&plan, &plan.default_selection());
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let dest = plan.dest_config_dir.join("clusters/c/x/aliases.yaml");
    assert!(std::fs::read_to_string(dest).unwrap().contains("v1/pods"));
}
