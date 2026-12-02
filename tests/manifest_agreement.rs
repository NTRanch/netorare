//! Manifest agreement: the crate version, server.json,
//! the agent card, and CITATION.cff must all name the
//! same version. A drift between them is a release
//! defect, caught here rather than at the registry.

use std::path::PathBuf;

fn repo_file(path: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(root.join(path)).unwrap_or_else(|e| panic!("read {path}: {e}"))
}

#[test]
fn all_version_surfaces_agree() {
    let version = env!("CARGO_PKG_VERSION");

    let server: serde_json::Value =
        serde_json::from_str(&repo_file("server.json")).expect("server.json parses");
    assert_eq!(server["version"].as_str(), Some(version), "server.json");
    assert_eq!(
        server["packages"][0]["version"].as_str(),
        Some(version),
        "server.json package"
    );

    let card: serde_json::Value =
        serde_json::from_str(&repo_file(".well-known/agent-card.json")).expect("card parses");
    assert_eq!(card["version"].as_str(), Some(version), "agent card");

    let citation = repo_file("CITATION.cff");
    assert!(
        citation.contains(&format!("version: {version}")),
        "CITATION.cff carries the crate version"
    );
}

#[test]
fn server_json_names_the_crate() {
    let server: serde_json::Value =
        serde_json::from_str(&repo_file("server.json")).expect("server.json parses");
    assert_eq!(server["name"].as_str(), Some("io.github.NTRanch/netorare"));
    assert_eq!(
        server["packages"][0]["identifier"].as_str(),
        Some("netorare")
    );
}
