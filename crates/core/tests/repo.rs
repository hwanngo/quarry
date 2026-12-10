//! Checks about the repository itself rather than about the code.

use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    // From crates/core to the workspace root.
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

/// The commands `just check` runs are the commands CI runs.
///
/// The README tells contributors that `just check` is what CI does, and a
/// `just check` that passes while CI fails is worse than having neither:
/// it turns a five-second local failure into a ten-minute remote one.
/// They drifted once already — the justfile had `-D warnings` and CI did
/// not, so a warning would have passed CI and failed every contributor who
/// ran the documented command.
#[test]
fn ci_runs_the_same_commands_as_just_check() {
    let justfile = std::fs::read_to_string(root().join("justfile")).expect("justfile");
    let ci = std::fs::read_to_string(root().join(".github/workflows/ci.yml")).expect("ci.yml");

    // Read out of the justfile rather than written here, so adding a flag
    // in one place is what the test notices.
    for recipe in ["fmt-check:", "lint:"] {
        for line in recipe_body(&justfile, recipe) {
            assert!(
                ci.contains(&line),
                "`{recipe}` runs `{line}` and ci.yml does not. Either add it to \
                 .github/workflows/ci.yml or take it out of the justfile; the \
                 README promises these agree."
            );
        }
    }

    // The test recipe passes the database URL through a variable, so its
    // line cannot be compared literally. The command itself still must be.
    assert!(
        ci.contains("cargo test --workspace --all-features"),
        "ci.yml must run the same test command the justfile does"
    );
}

/// The command lines of one recipe, up to the next unindented line.
fn recipe_body(justfile: &str, header: &str) -> Vec<String> {
    let start = justfile
        .find(header)
        .unwrap_or_else(|| panic!("the justfile has no `{header}` recipe"));
    let after = &justfile[start + header.len()..];
    let mut out = Vec::new();
    for line in after.lines().skip(1) {
        if !line.is_empty() && !line.starts_with(char::is_whitespace) {
            break;
        }
        let trimmed = line.trim();
        // Comments and shebangs are not commands.
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        out.push(trimmed.to_string());
    }
    assert!(!out.is_empty(), "`{header}` has no commands to compare");
    out
}
