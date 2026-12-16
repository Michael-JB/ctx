//! Repo-scoped panes: one pane that can run its command in any checkout
//! of its context.
//!
//! The pane shows a list of the context's checkouts and runs the command
//! in the selected one. When the command exits, the list is shown again.
//! The list is re-read from disk while it is shown, so a repo added to
//! the context appears without restarting the pane.

use std::path::Path;
use std::time::Duration;

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph, Widget};

use crate::config::Theme;
use crate::contexts::{self, Checkout};
use crate::errors::{Result, msg};
use crate::tui::theme_color;

// Shown on the border so the user can tell the list comes from ctx,
// not from the pane's command.
const OWNER: &str = "ctx";

// How often the list is re-read from disk.
const RESCAN: Duration = Duration::from_millis(500);

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Stay,
    Move(usize),
    Choose,
    Quit,
}

/// The effect of a key press on a list of `len` repos with the cursor at
/// `cursor`.
fn step(key: KeyEvent, cursor: usize, len: usize) -> Step {
    let last = len.saturating_sub(1);
    match key.code {
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => Step::Quit,
        KeyCode::Char('j') | KeyCode::Down => Step::Move((cursor + 1).min(last)),
        KeyCode::Char('k') | KeyCode::Up => Step::Move(cursor.saturating_sub(1)),
        KeyCode::Char('g') | KeyCode::Home => Step::Move(0),
        KeyCode::Char('G') | KeyCode::End => Step::Move(last),
        KeyCode::Enter | KeyCode::Char(' ') if len > 0 => Step::Choose,
        _ => Step::Stay,
    }
}

fn checkouts(root: &Path) -> Vec<Checkout> {
    contexts::containing(root)
        .map(|ctx| ctx.checkouts)
        .unwrap_or_default()
}

/// The data needed to draw the list.
struct View<'a> {
    theme: &'a Theme,
    command: &'a str,
    notice: Option<&'a str>,
    repos: &'a [Checkout],
    cursor: usize,
}

/// Draw the list as a bordered panel, styled like the TUI's panels and
/// scrolled so the cursor's row is visible.
fn render(view: &View, area: Rect, buffer: &mut Buffer) {
    let foreground = theme_color(&view.theme.foreground);
    let panel = Rect {
        height: area.height.saturating_sub(1),
        ..area
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme_color(&view.theme.border_active)))
        // Top border: the prompt on the left, the owner (ctx) on the right.
        .title(format!("Run {} in", view.command))
        .title_top(Line::from(OWNER).right_aligned());
    let inner = block.inner(panel);
    block.render(panel, buffer);

    let mut lines = Vec::new();
    if let Some(notice) = view.notice {
        lines.push(Line::from(notice).style(Style::default().fg(foreground).dim()));
    }
    if view.repos.is_empty() {
        lines.push(
            Line::from("no repos in this context").style(Style::default().fg(foreground).dim()),
        );
    }
    let window = (inner.height as usize).saturating_sub(lines.len()).max(1);
    let first = (view.cursor + 1).saturating_sub(window);
    for (index, checkout) in view.repos.iter().enumerate().skip(first).take(window) {
        let mut style = Style::default().fg(foreground);
        let mut text = checkout.repo.clone();
        if index == view.cursor {
            style = style
                .bg(theme_color(&view.theme.selection))
                .add_modifier(Modifier::BOLD);
            // Pad the text so the highlight covers the full row width.
            text = format!("{text:<width$}", width = inner.width as usize);
        }
        lines.push(Line::from(text).style(style));
    }
    Paragraph::new(lines).render(inner, buffer);

    let mut hints = Vec::new();
    for (key, label) in [("enter", "Run"), ("ctrl-c", "Quit")] {
        if !hints.is_empty() {
            hints.push(Span::raw("  "));
        }
        hints.push(Span::styled(key, Style::default().bold()));
        hints.push(Span::raw(" "));
        hints.push(Span::styled(label, Style::default().dim()));
    }
    let footer = Rect {
        y: area.y + panel.height,
        height: area.height - panel.height,
        ..area
    };
    Paragraph::new(Line::from(hints)).render(footer, buffer);
}

/// Let the user select a checkout of the context at `root`. Returns None
/// if the user quits.
fn pick(
    root: &Path,
    theme: &Theme,
    command: &str,
    notice: Option<&str>,
    mut at: Option<String>,
) -> std::io::Result<Option<Checkout>> {
    let mut terminal = ratatui::init();
    let picked = (|| loop {
        let repos = checkouts(root);
        // Track the cursor by repo name, not by index: the list can change
        // between rescans.
        let cursor = at
            .as_deref()
            .and_then(|repo| repos.iter().position(|checkout| checkout.repo == repo))
            .unwrap_or(0);
        let view = View {
            theme,
            command,
            notice,
            repos: &repos,
            cursor,
        };
        // ratatui writes only the cells that changed since the last frame.
        terminal.draw(|frame| render(&view, frame.area(), frame.buffer_mut()))?;
        if !event::poll(RESCAN)? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        match step(key, cursor, repos.len()) {
            Step::Stay => {}
            Step::Move(to) => at = repos.get(to).map(|checkout| checkout.repo.clone()),
            Step::Choose => return Ok(repos.into_iter().nth(cursor)),
            Step::Quit => return Ok(None),
        }
    })();
    ratatui::restore();
    picked
}

fn run_in(context: &str, checkout: &Checkout, command: &[String]) -> std::io::Result<()> {
    crate::proc::new_command(&command[0])
        .args(&command[1..])
        .current_dir(&checkout.path)
        .env("CTX_NAME", context)
        .env("CTX_REPO", &checkout.repo)
        .status()?;
    Ok(())
}

/// Run the picker for the context that contains `cwd`: repeatedly let
/// the user select a checkout and run `command` in it, until the user quits.
pub fn run(cwd: &Path, theme: &Theme, command: &[String]) -> Result<()> {
    let Some(ctx) = contexts::containing(cwd) else {
        return msg(format!("'{}' is not inside a context", cwd.display()));
    };
    let (root, context) = (ctx.path.as_path(), ctx.name);
    let title = command.join(" ");
    // With exactly one checkout, run the command in it directly the first
    // time.
    let mut next = match checkouts(root).as_slice() {
        [only] => Some(only.clone()),
        _ => None,
    };
    let mut at = None;
    let mut notice = None;
    loop {
        let checkout = match next.take() {
            Some(checkout) => checkout,
            None => match pick(root, theme, &title, notice.as_deref(), at.take())? {
                Some(checkout) => checkout,
                None => return Ok(()),
            },
        };
        notice = run_in(&context, &checkout, command)
            .err()
            .map(|err| format!("{}: {err}", command[0]));
        at = Some(checkout.repo);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::fixtures::test_env;
    use crate::git::fixtures::origin_repo;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn the_cursor_stays_within_the_list() {
        assert_eq!(step(key(KeyCode::Char('j')), 0, 3), Step::Move(1));
        assert_eq!(step(key(KeyCode::Down), 2, 3), Step::Move(2));
        assert_eq!(step(key(KeyCode::Char('k')), 0, 3), Step::Move(0));
        assert_eq!(step(key(KeyCode::Char('G')), 0, 3), Step::Move(2));
        assert_eq!(step(key(KeyCode::Char('g')), 2, 3), Step::Move(0));
    }

    #[test]
    fn enter_chooses_only_when_there_is_a_repo() {
        assert_eq!(step(key(KeyCode::Enter), 0, 2), Step::Choose);
        assert_eq!(step(key(KeyCode::Char(' ')), 1, 2), Step::Choose);
        assert_eq!(step(key(KeyCode::Enter), 0, 0), Step::Stay);
    }

    #[test]
    fn only_an_interrupt_gives_up() {
        let interrupt = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);

        assert_eq!(step(interrupt, 0, 2), Step::Quit);
        assert_eq!(step(key(KeyCode::Char('q')), 0, 2), Step::Stay);
        assert_eq!(step(key(KeyCode::Esc), 0, 2), Step::Stay);
    }

    fn repos(count: usize) -> Vec<Checkout> {
        (0..count)
            .map(|index| Checkout {
                repo: format!("repo-{index:02}"),
                path: Path::new("/w").join(index.to_string()),
            })
            .collect()
    }

    /// The screen's lines for a list of `count` repos in a pane `height` tall.
    fn screen(count: usize, cursor: usize, height: u16) -> (Vec<String>, Buffer) {
        let theme = Theme::default();
        let repos = repos(count);
        let view = View {
            theme: &theme,
            command: "lazygit",
            notice: None,
            repos: &repos,
            cursor,
        };
        let area = Rect::new(0, 0, 40, height);
        let mut buffer = Buffer::empty(area);
        render(&view, area, &mut buffer);
        let lines = (0..height)
            .map(|y| (0..40).map(|x| buffer[(x, y)].symbol()).collect::<String>())
            .collect();
        (lines, buffer)
    }

    #[test]
    fn the_list_is_a_panel_saying_what_picking_runs() {
        let (lines, _) = screen(2, 1, 8);

        assert!(lines[0].contains("Run lazygit in"), "{lines:?}");
        assert!(lines[0].trim_end_matches('╮').ends_with(OWNER));
        assert!(lines[1].contains("repo-00"));
        assert!(lines[2].contains("repo-01"));
        assert!(lines[7].contains("enter Run") && lines[7].contains("ctrl-c Quit"));
    }

    #[test]
    fn the_cursor_s_row_is_highlighted_across_the_panel() {
        let (_, buffer) = screen(2, 1, 8);

        let bold = |x, y| buffer[(x, y)].modifier.contains(Modifier::BOLD);
        // The last cell inside the border is bold on the cursor's row only.
        assert!(bold(38, 2));
        assert!(!bold(38, 1));
    }

    #[test]
    fn a_list_longer_than_the_pane_scrolls_to_the_cursor() {
        // Of 8 lines, 3 are used by the borders and the footer, so 5 repos fit.
        let (lines, _) = screen(30, 20, 8);

        let text = lines.join("\n");
        let shown: Vec<bool> = (0..30)
            .map(|index| text.contains(&format!("repo-{index:02}")))
            .collect();
        assert_eq!(shown.iter().filter(|shown| **shown).count(), 5);
        assert!(shown[16] && shown[20] && !shown[15] && !shown[21]);
    }

    #[test]
    fn the_command_runs_in_the_checkout_and_is_told_which() {
        let env = test_env();
        let origin = origin_repo(env.root());
        crate::repos::add_repo(&env.cfg, &origin.to_string_lossy(), None).unwrap();
        let ctx =
            crate::lifecycle::fixtures::create_context(&env.cfg, "origin", "feat", None).unwrap();
        let command: Vec<String> = ["sh", "-c", "echo \"$CTX_NAME $CTX_REPO $(pwd)\" > seen"]
            .iter()
            .map(|word| word.to_string())
            .collect();

        run_in(&ctx.name, &ctx.checkouts[0], &command).unwrap();

        let seen = std::fs::read_to_string(ctx.checkouts[0].path.join("seen")).unwrap();
        assert!(seen.starts_with("feat origin "));
        assert!(seen.trim().ends_with("/feat/origin"));
    }

    #[test]
    fn run_refuses_outside_a_context() {
        let env = test_env();

        let err =
            run(env.root(), &Theme::default(), &["true".to_string()]).expect_err("must reject");

        assert!(err.to_string().contains("not inside a context"));
    }
}
