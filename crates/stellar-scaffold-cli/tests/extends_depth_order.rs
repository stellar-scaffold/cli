use stellar_scaffold_cli::config::{CONFIG_FILE, Code, load};

fn codes(yaml: &str) -> Vec<Code> {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join(CONFIG_FILE), yaml).unwrap();
    let crates: Vec<(String, std::path::PathBuf)> = Vec::new();
    let loaded = load(dir.path(), Some(&crates), None);
    loaded.diagnostics.iter().map(|d| d.code).collect()
}

#[test]
fn extends_depth_limit_independent_of_declaration_order() {
    let child_first = "version: 2\nnetworks:\n  a: { extends: b }\n  b: { extends: c }\n  c: { extends: d }\n  d: { extends: local }\n  local: {}\n";
    let base_first = "version: 2\nnetworks:\n  local: {}\n  d: { extends: local }\n  c: { extends: d }\n  b: { extends: c }\n  a: { extends: b }\n";
    assert_eq!(codes(child_first), vec![Code::ExtendsChain]);
    assert_eq!(
        codes(base_first),
        vec![Code::ExtendsChain],
        "4-hop chain a→b→c→d→local accepted when declared base-first"
    );
}
