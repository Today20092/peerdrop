//! An app gets an unstable part of iroh only with an unstable feature of ours.

#![allow(clippy::unwrap_used)]

use std::process::Command;

#[test]
fn only_receive_grants_bring_the_unstable_part_of_iroh() {
    let uses = |more: &[&str]| {
        let tree = Command::new(env!("CARGO"))
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args(["tree", "--offline", "-e", "features", "-i", "iroh"])
            .args(more)
            .output()
            .unwrap();
        let said = String::from_utf8(tree.stdout).unwrap();
        assert!(
            tree.status.success(),
            "{}",
            String::from_utf8_lossy(&tree.stderr)
        );
        assert!(said.starts_with("iroh v"), "{said}");
        said.contains(r#"iroh feature "unstable-"#)
    };
    assert!(!uses(&["-p", "peerdrop"]));
    // The command turns the experiment on, the libraries do not. GitHub has all
    // their crates; a library-only build can lack some offline.
    if std::env::var_os("GITHUB_ACTIONS").is_some() {
        assert!(
            !uses(&[
                "-p",
                "peerdrop",
                "-p",
                "peerdrop-sendme",
                "-p",
                "peerdrop-localsend",
                "-p",
                "peerdrop-altersend",
                "-p",
                "peerdrop-wormhole"
            ]),
            "see cargo tree -e features -i iroh"
        );
    }
    assert!(uses(&[
        "-p",
        "peerdrop",
        "--features",
        "unstable-receive-grants"
    ]));
}
