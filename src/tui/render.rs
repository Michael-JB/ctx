//! Drawing the TUI.

use std::collections::HashMap;
use std::time::SystemTime;

use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Cell as TableCell, Clear, Paragraph, Row, Table, Wrap};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::bindings::panel_bindings;
use super::checklist::ChecklistLine;
use super::table::{Bracket, MIN_COLUMN_WIDTH, fit_widths};
use super::{CtxTui, Modal, Panel, PromptKind, SPINNER_FRAMES};

const COLUMN_SPACING: usize = 2;
// The top row's " ─┬" after the longest label.
const BRACKET_WIDTH: usize = 3;

impl CtxTui {
    pub fn render(&mut self, area: Rect, buffer: &mut ratatui::buffer::Buffer) {
        let filter_height = u16::from(self.filter.is_some());
        let [contexts_area, bottom_area, filter_area, footer_area] = Layout::vertical([
            Constraint::Fill(7),
            Constraint::Fill(3),
            Constraint::Length(filter_height),
            Constraint::Length(1),
        ])
        .areas(area);
        let [repos_area, archived_area] =
            Layout::horizontal([Constraint::Fill(1), Constraint::Fill(1)]).areas(bottom_area);
        self.areas = HashMap::from([
            (Panel::Contexts, contexts_area),
            (Panel::Repos, repos_area),
            (Panel::Archived, archived_area),
        ]);
        self.render_panel(Panel::Contexts, contexts_area, buffer);
        self.render_panel(Panel::Repos, repos_area, buffer);
        self.render_panel(Panel::Archived, archived_area, buffer);
        if self.filter.is_some() {
            self.render_filter(filter_area, buffer);
        }
        self.render_footer(footer_area, buffer);
        self.render_modal(area, buffer);
    }

    pub(super) fn render_panel(
        &mut self,
        panel: Panel,
        area: Rect,
        buffer: &mut ratatui::buffer::Buffer,
    ) {
        let theme = self.cfg.theme.clone();
        let busy = self.busy.contains(&panel);
        let focused = self.panel == panel && !self.filter_editing() && self.modal.is_none();
        let border = if focused {
            theme_color(&theme.border_active)
        } else {
            theme_color(&theme.border_inactive)
        };
        let mut title = panel.title().to_string();
        if busy {
            let frame = SPINNER_FRAMES[self.spinner_frame % SPINNER_FRAMES.len()];
            title = format!("{title} {frame}");
        }
        let border = Style::default().fg(border);
        let mut block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(border)
            .title(title);
        if panel == Panel::Contexts {
            let update = self.update.as_deref();
            block = block.title_top(version_line(border, update).right_aligned());
        }
        let inner = block.inner(area);
        block.render_widget(area, buffer);

        let table = self.table_mut(panel);
        // One header line inside the borders; the rest is a page of rows.
        table.page = inner.height.saturating_sub(1).max(1) as usize;
        let columns = table.headers.len();
        let now = SystemTime::now();
        let mut widths = vec![0usize; columns];
        for (index, header) in table.headers.iter().enumerate() {
            widths[index] = header.width();
        }
        for row in &table.rows {
            for (index, cell) in row.cells.iter().enumerate() {
                widths[index] = widths[index].max(cell.text_at(now).width());
            }
        }
        let label = table.label.filter(|_| table.has_multi_row_groups());
        let mut minimums = vec![MIN_COLUMN_WIDTH; columns];
        if let Some(column) = label {
            widths[column] += BRACKET_WIDTH;
            minimums[column] += BRACKET_WIDTH;
        }
        fit_widths(
            &mut widths,
            &minimums,
            inner.width as usize,
            COLUMN_SPACING,
            &table.give_way,
        );
        let shown = |column: &usize| widths[*column] > 0;
        // Structure, not emphasis: muted whether or not the panel has focus.
        let bracket_style = Style::default().fg(theme_color(&theme.border_inactive));
        let foreground = theme_color(&theme.foreground);
        let header = Row::new(
            table
                .headers
                .iter()
                .enumerate()
                .filter(|(column, _)| shown(column))
                .map(|(_, header)| TableCell::from(header.as_str())),
        )
        .style(Style::default().fg(foreground).bold());
        let mut base = Style::default().fg(foreground);
        if busy {
            base = base.add_modifier(Modifier::DIM);
        }
        // lazygit-style selection: only the focused panel shows its cursor;
        // bright-bold status colours keep their contrast on it.
        let highlight = if focused {
            Style::default()
                .bg(theme_color(&theme.selection))
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let rows: Vec<Row> = table
            .rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                // The widget highlights the cursor's row. The other rows of the
                // group are styled here to match.
                let grouped = index != table.cursor && table.in_cursor_group(index);
                let base = if row.dim {
                    base.add_modifier(Modifier::DIM)
                } else {
                    base
                };
                let bracket = table.bracket(index);
                let continues = matches!(bracket, Some(Bracket::Middle | Bracket::Bottom));
                let cells = row.cells.iter().enumerate();
                Row::new(
                    cells
                        .filter(|(column, _)| shown(column))
                        .map(|(column, cell)| {
                            let mut style = base;
                            if let Some(name) = cell.style {
                                style = style.patch(status_style(name));
                            }
                            let text = cell.text_at(now);
                            if Some(column) == label
                                && let Some(bracket) = bracket
                            {
                                return label_cell(
                                    text,
                                    style,
                                    bracket,
                                    widths[column],
                                    bracket_style,
                                );
                            }
                            if continues && table.shared.contains(&column) {
                                return TableCell::from("");
                            }
                            TableCell::from(text).style(style)
                        }),
                )
                .style(if grouped { highlight } else { Style::default() })
            })
            .collect();
        table
            .view
            .select((!table.rows.is_empty()).then_some(table.cursor));
        let widget = Table::new(
            rows,
            widths
                .iter()
                .filter(|width| **width > 0)
                .map(|width| Constraint::Length(*width as u16))
                .collect::<Vec<_>>(),
        )
        .header(header)
        .column_spacing(COLUMN_SPACING as u16)
        .row_highlight_style(highlight);
        ratatui::widgets::StatefulWidget::render(widget, inner, buffer, &mut table.view);
    }

    pub(super) fn render_filter(&self, area: Rect, buffer: &mut ratatui::buffer::Buffer) {
        let Some(filter) = &self.filter else {
            return;
        };
        let value = filter.query.value();
        let line = if !filter.editing {
            Line::from(Span::styled(format!(" /{value}"), Style::default().dim()))
        } else if value.is_empty() {
            Line::from(vec![
                Span::raw(" /"),
                Span::styled("filter", Style::default().dim()),
            ])
        } else {
            Line::from(format!(" /{value}"))
        };
        Paragraph::new(line).render_widget(area, buffer);
    }

    pub(super) fn render_footer(&self, area: Rect, buffer: &mut ratatui::buffer::Buffer) {
        let common = [
            ("/", "Filter"),
            ("R", "Refresh"),
            ("q", "Quit"),
            ("?", "Help"),
        ];
        let mut bindings: Vec<(&str, &str)> = panel_bindings(self.panel)
            .iter()
            .map(|binding| binding.footer)
            .chain(common)
            .collect();
        if self.filter.is_some() && !self.filter_editing() {
            bindings.insert(0, ("esc", "Clear filter"));
        }
        let mut spans = Vec::new();
        for (key, label) in &bindings {
            if !spans.is_empty() {
                spans.push(Span::raw("  "));
            }
            spans.push(Span::styled(*key, Style::default().bold()));
            spans.push(Span::raw(" "));
            spans.push(Span::styled(*label, Style::default().dim()));
        }
        Paragraph::new(Line::from(spans)).render_widget(area, buffer);
    }

    pub(super) fn render_modal(&mut self, area: Rect, buffer: &mut ratatui::buffer::Buffer) {
        self.button_areas.clear();
        let Some(modal) = &self.modal else {
            return;
        };
        // The help dialog sizes to its widest binding line; the rest stay
        // at the classic dialog width.
        let width = match modal {
            Modal::Help { panel } => {
                let bindings = panel_keybindings(*panel);
                let pad = bindings
                    .iter()
                    .map(|(key, _)| key.chars().count())
                    .max()
                    .unwrap_or(0)
                    + 3;
                let widest = bindings
                    .iter()
                    .map(|(_, desc)| pad + desc.chars().count())
                    .max()
                    .unwrap_or(0) as u16;
                widest + 6
            }
            _ => 60,
        };
        let width = width.min(area.width.saturating_sub(4)).max(20);
        let inner_width = width.saturating_sub(6) as usize;
        // Title, body, whether an input field follows, confirm buttons.
        type ModalParts<'a> = (
            Option<String>,
            Vec<Line<'a>>,
            bool,
            Option<(&'a str, usize)>,
        );
        let (title, body_lines, has_input, buttons): ModalParts = match modal {
            Modal::Prompt { title, .. } => (Some(title.clone()), Vec::new(), true, None),
            Modal::Alert { message } => {
                // Errors quote whatever failed (git argv, paths); the text
                // renders verbatim, never as markup.
                (None, wrapped_lines(message, inner_width), false, None)
            }
            Modal::Help { panel } => {
                let bindings = panel_keybindings(*panel);
                // Pad keys to the longest so the descriptions align.
                let pad = bindings
                    .iter()
                    .map(|(key, _)| key.chars().count())
                    .max()
                    .unwrap_or(0)
                    + 3;
                let mut lines = vec![Line::from(format!("Keybindings ({})", panel.name()))];
                lines.push(Line::default());
                for (key, desc) in bindings {
                    let fill = " ".repeat(pad - key.chars().count());
                    lines.push(Line::from(format!("{key}{fill}{desc}")));
                }
                (None, lines, false, None)
            }
            Modal::Checklist(list) => {
                // Show as many names as fit on the screen, within limits.
                let window = (area.height as usize).saturating_sub(12).clamp(5, 30);
                let lines = list
                    .lines(window)
                    .into_iter()
                    .map(|(text, kind)| {
                        let style = match kind {
                            ChecklistLine::Name => Style::default(),
                            ChecklistLine::AtCursor => {
                                Style::default().add_modifier(Modifier::REVERSED)
                            }
                            ChecklistLine::Note => Style::default().dim(),
                        };
                        Line::from(text).style(style)
                    })
                    .collect();
                (Some(list.heading()), lines, false, None)
            }
            Modal::Confirm {
                message,
                confirm_label,
                selected,
                ..
            } => (
                None,
                wrapped_lines(message, inner_width),
                false,
                Some((confirm_label, *selected)),
            ),
        };
        let mut height = body_lines.len() as u16 + 4;
        if title.is_some() {
            height += 2;
        }
        if has_input {
            height += 3;
        }
        if buttons.is_some() {
            height += 2;
        }
        let height = height.min(area.height);
        let popup = Rect {
            x: area.x + (area.width.saturating_sub(width)) / 2,
            y: area.y + (area.height.saturating_sub(height)) / 2,
            width,
            height,
        };
        Clear.render_widget(popup, buffer);
        let block = Block::bordered().border_type(BorderType::Rounded);
        let inner = block.inner(popup);
        block.render_widget(popup, buffer);
        let inner = inner.inner(Margin::new(2, 1));
        let mut y = inner.y;
        if let Some(title) = title {
            Paragraph::new(title).render_widget(
                Rect {
                    height: 1,
                    y,
                    ..inner
                },
                buffer,
            );
            y += 2;
        }
        if !body_lines.is_empty() {
            let height = body_lines.len() as u16;
            Paragraph::new(body_lines)
                .wrap(Wrap { trim: false })
                .render_widget(Rect { height, y, ..inner }, buffer);
            y += height + 1;
        }
        if has_input
            && let Some(Modal::Prompt {
                input,
                placeholder,
                kind,
                ..
            }) = &self.modal
        {
            let field = Rect {
                height: 3,
                y,
                ..inner
            };
            let border_active = theme_color(&self.cfg.theme.border_active);
            let block = Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(border_active));
            let text_area = block.inner(field);
            block.render_widget(field, buffer);
            let value = input.value();
            let line = if value.is_empty() {
                Line::from(Span::styled(*placeholder, Style::default().dim()))
            } else if matches!(kind, PromptKind::RepoPassword { .. }) {
                Line::from("*".repeat(value.chars().count()))
            } else {
                Line::from(value.to_string())
            };
            Paragraph::new(line).render_widget(text_area, buffer);
            // A visible cursor: invert the cell the input writes next.
            let cursor_x = text_area.x + (input.visual_cursor() as u16).min(text_area.width - 1);
            if let Some(cell) = buffer.cell_mut((cursor_x, text_area.y)) {
                cell.set_style(Style::default().add_modifier(Modifier::REVERSED));
            }
        }
        if let Some((label, selected)) = buttons {
            let confirm = format!("[ {label} ]");
            let cancel = "[ Cancel ]".to_string();
            let total = (confirm.chars().count() + 2 + cancel.chars().count()) as u16;
            let start = inner.x + inner.width.saturating_sub(total);
            let confirm_area = Rect {
                x: start,
                y,
                width: confirm.chars().count() as u16,
                height: 1,
            };
            let cancel_area = Rect {
                x: start + confirm_area.width + 2,
                y,
                width: cancel.chars().count() as u16,
                height: 1,
            };
            let selected_style = Style::default().add_modifier(Modifier::REVERSED);
            Paragraph::new(Span::styled(
                confirm,
                if selected == 0 {
                    selected_style.fg(Color::LightRed)
                } else {
                    Style::default().fg(Color::LightRed)
                },
            ))
            .render_widget(confirm_area, buffer);
            Paragraph::new(Span::styled(
                cancel,
                if selected == 1 {
                    selected_style
                } else {
                    Style::default()
                },
            ))
            .render_widget(cancel_area, buffer);
            self.button_areas = vec![confirm_area, cancel_area];
        }
    }
}

/// A group's label cell with its piece of the bracket. Every piece ends at
/// the column's last character, so the pieces line up at any width.
fn label_cell(
    text: String,
    style: Style,
    bracket: Bracket,
    width: usize,
    bracket_style: Style,
) -> TableCell<'static> {
    let (text, piece) = match bracket {
        Bracket::Top => {
            // A squeezed label gives way to the bracket.
            let room = width.saturating_sub(BRACKET_WIDTH);
            let mut used = 0;
            let text: String = text
                .chars()
                .take_while(|c| {
                    used += c.width().unwrap_or(0);
                    used <= room
                })
                .collect();
            let fill = width.saturating_sub(text.width() + 2);
            let leader = format!(" {}┬", "─".repeat(fill));
            (text, leader)
        }
        Bracket::Middle => (
            String::new(),
            format!("{}├", " ".repeat(width.saturating_sub(1))),
        ),
        Bracket::Bottom => (
            String::new(),
            format!("{}└", " ".repeat(width.saturating_sub(1))),
        ),
    };
    // The label keeps its row's style, which the bracket must not pick up.
    TableCell::from(Line::from(vec![
        Span::styled(text, style),
        Span::styled(piece, bracket_style),
    ]))
}

pub(super) fn wrapped_lines(message: &str, width: usize) -> Vec<Line<'static>> {
    // Wrap by display width, not character count: a double-width character
    // would otherwise overflow the popup and clip the message tail.
    let width = width.max(10);
    let mut lines = Vec::new();
    for raw in message.lines() {
        if raw.is_empty() {
            lines.push(Line::default());
            continue;
        }
        let mut current = String::new();
        let mut used = 0;
        for ch in raw.chars() {
            let ch_width = ch.width().unwrap_or(0);
            if used + ch_width > width && !current.is_empty() {
                lines.push(Line::from(std::mem::take(&mut current)));
                used = 0;
            }
            current.push(ch);
            used += ch_width;
        }
        if !current.is_empty() {
            lines.push(Line::from(current));
        }
    }
    lines
}

pub(super) fn panel_keybindings(panel: Panel) -> Vec<(&'static str, &'static str)> {
    let common: &[(&str, &str)] = &[
        ("j / k / ↓ / ↑", "move within panel"),
        ("g / G", "jump to top / bottom"),
        ("h / l / ← / → / tab / shift-tab", "switch panel"),
        ("1 / 2 / 3", "jump to panel"),
        ("/", "fuzzy filter by repo and name"),
        ("R", "refresh"),
        ("?", "this help"),
        ("q / ctrl+c", "quit"),
    ];
    panel_bindings(panel)
        .iter()
        .map(|binding| binding.help)
        .chain(common.iter().copied())
        .collect()
}

/// Map a theme colour (ansi name or hex) onto a terminal colour.
pub(crate) fn theme_color(name: &str) -> Color {
    if let Some(hex) = name.strip_prefix('#')
        && hex.len() == 6
        && let Ok(value) = u32::from_str_radix(hex, 16)
    {
        return Color::Rgb((value >> 16) as u8, (value >> 8) as u8, value as u8);
    }
    match name {
        "ansi_default" => Color::Reset,
        "ansi_black" => Color::Black,
        "ansi_red" => Color::Red,
        "ansi_green" => Color::Green,
        "ansi_yellow" => Color::Yellow,
        "ansi_blue" => Color::Blue,
        "ansi_magenta" => Color::Magenta,
        "ansi_cyan" => Color::Cyan,
        "ansi_white" => Color::White,
        _ => Color::Reset,
    }
}

/// This build's version, for the Contexts panel's top border, with the
/// newer release after it when one is known. A segment of border trails it
/// so the text sits one cell in from the corner while the frame stays
/// continuous.
pub(super) fn version_line(border: Style, update: Option<&str>) -> Line<'static> {
    let mut spans = vec![Span::styled(
        concat!("v", env!("CARGO_PKG_VERSION")),
        Style::default().dim(),
    )];
    if let Some(version) = update {
        spans.push(Span::styled(
            format!(" (v{version} available)"),
            Style::default().fg(Color::LightYellow),
        ));
    }
    spans.push(Span::styled(
        BorderType::Rounded.to_border_set().horizontal_top,
        border,
    ));
    Line::from(spans)
}

/// A status vocabulary style ("bold bright_green") as a terminal style.
pub(super) fn status_style(name: &str) -> Style {
    let mut style = Style::default();
    for word in name.split_whitespace() {
        style = match word {
            "bold" => style.add_modifier(Modifier::BOLD),
            "bright_green" => style.fg(Color::LightGreen),
            "bright_cyan" => style.fg(Color::LightCyan),
            "bright_yellow" => style.fg(Color::LightYellow),
            "bright_red" => style.fg(Color::LightRed),
            "bright_magenta" => style.fg(Color::LightMagenta),
            "bright_black" => style.fg(Color::DarkGray),
            _ => style,
        };
    }
    style
}

/// Widget rendering without a Frame, so tests can draw into a plain buffer.
pub(super) trait RenderWidget {
    fn render_widget(self, area: Rect, buffer: &mut ratatui::buffer::Buffer);
}

impl<W: ratatui::widgets::Widget> RenderWidget for W {
    fn render_widget(self, area: Rect, buffer: &mut ratatui::buffer::Buffer) {
        self.render(area, buffer);
    }
}
