//! Diagnostics reporting and exit gating shared by the commands that run the
//! static-check + POG pipeline (`rossi build`, `rossi export --build`).
//!
//! Both commands produce the same shape — one `(archive prefix, BuildResult)`
//! per project — and must report and gate on it identically, so a broken
//! project can never slide through CI under either entry point.

use std::fs;
use std::path::PathBuf;

use rossi::NamedComponent;
use rossi_build::project::{DiscoveredProject, discover_projects, duplicate_component_name};
use rossi_build::repack::repackage_zip_bytes_multi;
use rossi_build::rodin_ids::RodinIds;
use rossi_build::{BuildResult, Project, ProjectComponent, Severity, build};

use super::eventb_io::{self, CmdResult};

/// Human-readable name for a project's archive prefix (the flat/root
/// project has an empty prefix).
pub(crate) fn project_label(prefix: &str) -> &str {
    if prefix.is_empty() {
        "(root)"
    } else {
        prefix.trim_end_matches('/')
    }
}

pub(crate) fn report_diagnostics(results: &[(String, BuildResult)]) {
    // A diagnostic's Display carries only the bare component name, so in a
    // multi-project archive (where sibling projects can share component names)
    // print a per-project header to disambiguate which project each came from.
    let multi = results.len() > 1;
    for (prefix, result) in results {
        if multi && !result.diagnostics.is_empty() {
            let label = project_label(prefix);
            eprintln!("--- {label} ---");
        }
        for d in &result.diagnostics {
            eprintln!("{d}");
        }
    }
}

/// Labels of the projects that failed outright — duplicate component names
/// (EB019) or a dependency cycle (EB007/EB008) — and so produced nothing.
fn failed_labels(results: &[(String, BuildResult)]) -> Vec<&str> {
    results
        .iter()
        .filter(|(_, r)| r.failed_outright())
        .map(|(prefix, _)| project_label(prefix))
        .collect()
}

/// Static-check each discovered project, returning one
/// `(archive prefix, BuildResult)` per project — the shared check step of
/// `rossi build` and `rossi export --build`, so prefixes and handle URIs can
/// never diverge between the two.
pub(crate) fn build_discovered(projects: Vec<DiscoveredProject>) -> Vec<(String, BuildResult)> {
    projects
        .into_iter()
        .map(|dp| (dp.prefix.clone(), build(&dp.into_project())))
        .collect()
}

/// [`build_discovered`] for a source archive whose projects are not yet
/// discovered — `rossi build`'s zip-input path.
pub(crate) fn build_archive_projects(
    zip_bytes: &[u8],
    fallback_name: &str,
) -> CmdResult<Vec<(String, BuildResult)>> {
    Ok(build_discovered(discover_projects(
        zip_bytes,
        fallback_name,
    )?))
}

/// Repackage the source archive with each project's checked files dropped
/// under its own prefix.
pub(crate) fn repack_results(
    src_bytes: &[u8],
    results: &[(String, BuildResult)],
) -> std::io::Result<Vec<u8>> {
    repackage_zip_bytes_multi(
        src_bytes,
        results
            .iter()
            .map(|(prefix, result)| (prefix.as_str(), result)),
    )
}

/// The pre-write gate: when **no** project produced checked output there is
/// nothing worth writing — report the diagnostics and fail. Otherwise return
/// the outright-failed labels for [`gate_after_write`]. Healthy sibling
/// projects in a multi-project archive still get their output written.
pub(crate) fn gate_before_write(results: &[(String, BuildResult)]) -> CmdResult<Vec<&str>> {
    let failed = failed_labels(results);
    if results.len() == failed.len() && !failed.is_empty() {
        report_diagnostics(results);
        return Err("no project produced checked output; see the diagnostics above".into());
    }
    Ok(failed)
}

/// The post-write exit gate: fail on outright-failed sibling projects, then
/// on any error diagnostic, so a broken project cannot slide through CI.
/// `output_noun` names the written artifact in the message ("checked output"
/// for `rossi build`, "the output" for `rossi export --build`).
pub(crate) fn gate_after_write(
    results: &[(String, BuildResult)],
    failed: &[&str],
    output_noun: &str,
) -> CmdResult<()> {
    if !failed.is_empty() {
        return Err(format!(
            "project(s) {} produced no checked output; see the diagnostics above",
            failed.join(", ")
        )
        .into());
    }
    let errors = error_diagnostic_count(results);
    if errors > 0 {
        return Err(format!(
            "{errors} error diagnostic(s); {output_noun} was still written \
             (erroneous elements are dropped and their files marked inaccurate)"
        )
        .into());
    }
    Ok(())
}

/// Parse the `.eventb`/`.txt` files of one project into its components,
/// flattened in order. Shared by `rossi build`'s text-input path and
/// `rossi export`.
pub(crate) fn parse_eventb_files(
    files: &[PathBuf],
    verbose: bool,
) -> CmdResult<Vec<NamedComponent>> {
    let mut components = Vec::new();
    let mut sources = Vec::new();
    for path in files {
        if verbose {
            eprintln!("Parsing: {}", path.display());
        }
        let label = path.display().to_string();
        let source = fs::read_to_string(path)?;
        let parsed = eventb_io::parse_text_components(&label, &source)?;
        sources.extend(std::iter::repeat_n(label, parsed.len()));
        components.extend(parsed);
    }
    reject_duplicate_names(sources, components)
}

/// Hand `components` back unless two of them share a name. A component's
/// name is its file name inside the Rodin project, so they cannot both be
/// written, and the project is invalid regardless.
///
/// `sources` names, per component, the text it was read from. The failure is
/// the checker's own EB019 diagnostic over those names, so it lists the files
/// the user can act on, in the words `rossi validate` uses.
pub(crate) fn reject_duplicate_names(
    sources: Vec<String>,
    mut components: Vec<NamedComponent>,
) -> CmdResult<Vec<NamedComponent>> {
    if duplicate_component_name(&components).is_none() {
        return Ok(components);
    }
    for (named, source) in components.iter_mut().zip(sources) {
        named.filename = source;
    }
    // The project name takes no part in the diagnostic.
    report_diagnostics(&[(String::new(), eb019_result("", components))]);
    Err("duplicate component names; nothing was written".into())
}

/// The EB019 duplicate-component-name failure for one project, assembled
/// directly (serialising into a Rodin source archive is impossible — a
/// component's name is its entry filename), so the failure surfaces as the
/// SC's diagnostic instead of a zip-writer error.
fn eb019_result(name: &str, components: Vec<NamedComponent>) -> BuildResult {
    let project = Project::new(
        name,
        components
            .into_iter()
            .map(|nc| ProjectComponent {
                filename: nc.filename,
                component: nc.component,
                rodin_ids: RodinIds::default(),
                source: None,
            })
            .collect(),
    );
    build(&project)
}

/// Total error diagnostics across all projects.
pub(crate) fn error_diagnostic_count(results: &[(String, BuildResult)]) -> usize {
    results
        .iter()
        .flat_map(|(_, r)| &r.diagnostics)
        .filter(|d| d.severity == Severity::Error)
        .count()
}
