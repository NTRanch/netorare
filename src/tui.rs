//! The netorare TUI — a full-screen terminal front desk
//! for the same alignment map the MCP tools serve.
//!
//! Two pages. Page one: the five domain areas, the
//! selected area's estate home, Netorare's role, and its
//! state, plus a model-census summary line when
//! `NETORARE_MODEL_DIR` names a directory. Page two
//! (Tab): the track jobs and the artefact registry —
//! every submitted run with its status and gate
//! verdicts. Keys: `j`/`k` or the arrow keys move, Tab
//! switches pages, `r` refreshes, `q` or Esc quits.
//!
//! The renders are pure functions so the gate tests
//! exercise the exact lines the terminal shows; the
//! event loop is a thin shell over them. The TUI is
//! read-only: jobs are submitted through the MCP tools
//! or `netorare --run-job`.

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{Event, KeyCode, KeyEventKind, read};
use crossterm::style::Print;
use crossterm::terminal::{
    Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode,
    enable_raw_mode, size,
};
use crossterm::{execute, queue};

/// A one-line census summary for the TUI header, or the
/// reason there is none.
fn census_summary() -> String {
    let root = match std::env::var("NETORARE_MODEL_DIR") {
        Ok(root) => root,
        Err(_) => match crate::config::get().model_dir {
            Some(dir) => dir.display().to_string(),
            None => return "model census: NETORARE_MODEL_DIR not set".to_string(),
        },
    };
    match crate::census::census_dir(&PathBuf::from(&root)) {
        Ok(report) => {
            let entries = report["entries"].as_array().map_or(0, Vec::len);
            let unscanned = report["entries"].as_array().map_or(0, |list| {
                list.iter()
                    .filter(|e| e["intake_state"] == "unscanned")
                    .count()
            });
            let excluded = report["entries"].as_array().map_or(0, |list| {
                list.iter()
                    .filter(|e| e["intake_state"] == "hard-excluded")
                    .count()
            });
            format!(
                "model census: {entries} artefacts under {root} ({unscanned} unscanned, {excluded} hard-excluded)"
            )
        }
        Err(e) => format!("model census: {e}"),
    }
}

/// The jobs snapshot: run records plus the registry
/// size, read from the jobs root.
fn jobs_snapshot() -> (Vec<serde_json::Value>, usize) {
    let root = crate::jobs::jobs_root();
    let jobs = crate::jobs::list_jobs(&root);
    let entries = crate::jobs::read_registry(&root).len();
    (jobs, entries)
}

/// Wrap `text` at `width` columns with a fixed indent.
fn wrap(text: &str, indent: &str, width: usize) -> Vec<String> {
    let budget = width.saturating_sub(indent.len()).max(8);
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        if current.is_empty() {
            current = word.to_string();
        } else if current.len() + 1 + word.len() <= budget {
            current.push(' ');
            current.push_str(word);
        } else {
            lines.push(format!("{indent}{current}"));
            current = word.to_string();
        }
    }
    if !current.is_empty() {
        lines.push(format!("{indent}{current}"));
    }
    lines
}

/// Truncate every line to `width` columns.
fn clip(lines: Vec<String>, width: usize) -> Vec<String> {
    lines
        .into_iter()
        .map(|line| {
            if line.chars().count() > width {
                line.chars().take(width).collect()
            } else {
                line
            }
        })
        .collect()
}

/// The map page as lines — the pure render the tests
/// gate on. `selected` indexes the five fleet areas.
pub fn render_lines(selected: usize, census_line: &str, width: usize) -> Vec<String> {
    let map = crate::tools::fleet_map();
    let areas = map["areas"].as_array().cloned().unwrap_or_default();
    let mut lines = vec![
        format!(
            "netorare {} — the NSFW fleet's model-alignment front desk",
            env!("CARGO_PKG_VERSION")
        ),
        census_line.to_string(),
        String::new(),
    ];
    for (i, area) in areas.iter().enumerate() {
        let marker = if i == selected { ">" } else { " " };
        lines.push(format!(
            "{marker} {:<14} {}",
            area["area"].as_str().unwrap_or(""),
            area["v0_state"].as_str().unwrap_or("")
        ));
    }
    lines.push(String::new());
    if let Some(area) = areas.get(selected) {
        lines.push(format!("area: {}", area["area"].as_str().unwrap_or("")));
        lines.push("estate home:".to_string());
        lines.extend(wrap(
            area["estate_home"].as_str().unwrap_or(""),
            "  ",
            width,
        ));
        lines.push("netorare role:".to_string());
        lines.extend(wrap(
            area["netorare_role"].as_str().unwrap_or(""),
            "  ",
            width,
        ));
    }
    lines.push(String::new());
    lines.push(format!(
        "intake: {}",
        map["intake_law"].as_str().unwrap_or("")
    ));
    lines.push(format!(
        "serving: {}",
        map["serving_law"].as_str().unwrap_or("")
    ));
    lines.push(String::new());
    lines.push("j/k or arrows: move · tab: jobs page · r: refresh census · q: quit".to_string());
    clip(lines, width)
}

/// The jobs page as lines — the pure render the tests
/// gate on. One block per job: identity and status,
/// then its gate verdicts.
pub fn render_jobs_lines(
    jobs: &[serde_json::Value],
    registry_entries: usize,
    width: usize,
) -> Vec<String> {
    let mut lines = vec![
        format!("netorare {} — jobs & registry", env!("CARGO_PKG_VERSION")),
        format!(
            "jobs root: {} · registered artefacts: {registry_entries}",
            crate::jobs::jobs_root().display()
        ),
        String::new(),
    ];
    if jobs.is_empty() {
        lines.push(
            "no jobs yet — submit one via finetune_run / lora_train / abliteration_run, or `netorare --run-job spec.json`"
                .to_string(),
        );
    }
    for job in jobs.iter().take(12) {
        lines.extend(wrap(
            &format!(
                "{}  [{}] {} — {}",
                job["job_id"].as_str().unwrap_or("?"),
                job["track"].as_str().unwrap_or("?"),
                job["name"].as_str().unwrap_or("?"),
                job["status"].as_str().unwrap_or("?"),
            ),
            "",
            width,
        ));
        let verdicts: Vec<String> = job["gates"].as_array().map_or_else(Vec::new, |gates| {
            gates
                .iter()
                .map(|g| {
                    format!(
                        "{}={}",
                        g["name"].as_str().unwrap_or("?"),
                        g["verdict"].as_str().unwrap_or("?")
                    )
                })
                .collect()
        });
        if !verdicts.is_empty() {
            lines.extend(wrap(
                &format!("gates: {}", verdicts.join(", ")),
                "  ",
                width,
            ));
        }
    }
    lines.push(String::new());
    lines.push("tab: map page · r: refresh jobs · q: quit".to_string());
    clip(lines, width)
}

/// Run the TUI until the operator quits. Restores the
/// terminal on every exit path.
pub fn run() -> std::io::Result<()> {
    let mut out = std::io::stdout();
    enable_raw_mode()?;
    execute!(out, EnterAlternateScreen, Hide)?;
    let result = event_loop(&mut out);
    execute!(out, Show, LeaveAlternateScreen)?;
    disable_raw_mode()?;
    result
}

fn event_loop(out: &mut impl Write) -> std::io::Result<()> {
    let area_count = crate::tools::fleet_map()["areas"]
        .as_array()
        .map_or(0, Vec::len);
    let mut selected = 0usize;
    let mut page = 0usize;
    let mut census_line = census_summary();
    let (mut jobs, mut registry_count) = jobs_snapshot();
    loop {
        let (cols, rows) = size()?;
        let lines = if page == 0 {
            render_lines(selected, &census_line, usize::from(cols))
        } else {
            render_jobs_lines(&jobs, registry_count, usize::from(cols))
        };
        queue!(out, MoveTo(0, 0))?;
        for (i, line) in lines.iter().take(usize::from(rows)).enumerate() {
            queue!(
                out,
                MoveTo(0, u16::try_from(i).unwrap_or(u16::MAX)),
                Clear(ClearType::CurrentLine),
                Print(line)
            )?;
        }
        out.flush()?;
        if crossterm::event::poll(Duration::from_millis(250))?
            && let Event::Key(key) = read()?
        {
            if key.kind != KeyEventKind::Press {
                continue;
            }
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                KeyCode::Char('j') | KeyCode::Down => {
                    selected = (selected + 1).min(area_count.saturating_sub(1));
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    selected = selected.saturating_sub(1);
                }
                KeyCode::Tab => page = 1 - page,
                KeyCode::Char('r') => {
                    census_line = census_summary();
                    let fresh = jobs_snapshot();
                    jobs = fresh.0;
                    registry_count = fresh.1;
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_shows_all_five_areas_and_the_quit_hint() {
        let lines = render_lines(0, "census: none", 100);
        let text = lines.join("\n");
        for area in [
            "abliteration",
            "fine_tuning",
            "lora",
            "skills",
            "tool_calls",
        ] {
            assert!(text.contains(area), "missing area {area}");
        }
        assert!(text.contains("q: quit"));
        assert!(
            text.contains("Apostate"),
            "abliteration home must name Apostate"
        );
    }

    #[test]
    fn render_marks_the_selected_area() {
        let lines = render_lines(2, "census: none", 100);
        let marked: Vec<&String> = lines.iter().filter(|l| l.starts_with('>')).collect();
        assert_eq!(marked.len(), 1);
        assert!(marked[0].contains("lora"));
    }

    #[test]
    fn jobs_page_names_jobs_and_verdicts() {
        let jobs = vec![serde_json::json!({
            "job_id": "job-1-x",
            "track": "finetune",
            "name": "fixture",
            "status": "registered",
            "gates": [{"name": "identity", "verdict": "recorded"}],
        })];
        let text = render_jobs_lines(&jobs, 3, 100).join("\n");
        assert!(text.contains("job-1-x"));
        assert!(text.contains("identity=recorded"));
        assert!(text.contains("registered artefacts: 3"));
    }

    #[test]
    fn jobs_page_empty_state_is_honest() {
        let text = render_jobs_lines(&[], 0, 100).join("\n");
        assert!(text.contains("no jobs yet"));
    }
}
