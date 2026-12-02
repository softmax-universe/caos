//! Repository context derived from the session tree.
use super::*;

pub(super) fn context(view: &Session<'_>) -> Result<String, String> {
    let entries = view
        .source_trees()?
        .into_iter()
        .map(|(path, entry)| json!({"path":path,"commit":entry.commit}))
        .collect::<Vec<_>>();
    Ok(format!(
        "\n\nCurrent commit entries: {}",
        serde_json::to_string(&entries).map_err(|e| e.to_string())?
    ))
}

/// Each source tree's own instructions, as its `AGENTS.md`.
///
/// It does NOT list that tree's tools. Enumerating them here meant the system
/// prompt grew per source tree and changed whenever a session gained one,
/// re-keying the prompt mid-run; a repository tool is reached by path instead,
/// through `tool_help` and `run_tool` (SPEC, "CaosTools"). What a repository
/// says about its own tools belongs in the `AGENTS.md` this does carry.
pub(super) fn repository_context(view: &Session<'_>, roots: &[String]) -> Result<String, String> {
    let mut context = String::new();
    for ((name, _), root) in view.source_trees()?.iter().zip(roots) {
        let rules = Path::new(root).join("AGENTS.md");
        if rules.exists() {
            caos(["get", path(&rules)])?;
            let text =
                fs::read_to_string(&rules).map_err(|e| format!("reading {name}/AGENTS.md: {e}"))?;
            let bounded: String = text.chars().take(64_000).collect();
            context.push_str(&format!("

Repository instructions for source tree {name:?} only (follow applicable nested AGENTS.md when editing):
{bounded}"));
        }
    }
    Ok(context)
}
