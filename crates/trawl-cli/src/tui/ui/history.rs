// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use trawl_api::zone::{DisplayZone, present_human};
use trawl_core::sanitize::sanitize_display_text;

use crate::tui::App;
use crate::tui::highlight::Highlighter;

pub fn render_detail_pane(app: &App, frame: &mut Frame<'_>, area: Rect) {
    let theme = &app.theme;
    let selected = app.panel.history_selected;
    let Some(ref history) = app.history_cache else {
        return;
    };
    let Some(entry) = history.entries.get(selected) else {
        return;
    };

    let highlighter = Highlighter::new(app.schema_cache.as_ref(), &app.theme.syntax);

    let mut lines: Vec<Line<'static>> = Vec::new();

    let (status_label, status_color) = match entry.status {
        trawl_client::QueryStatus::Success => ("success", theme.status_success),
        trawl_client::QueryStatus::Error => ("error", theme.status_error),
        trawl_client::QueryStatus::Timeout => ("timeout", theme.status_warning),
    };
    lines.push(Line::from(Span::styled(
        status_label,
        Style::default()
            .fg(status_color)
            .add_modifier(Modifier::BOLD),
    )));

    let sep_width = area.width.min(35) as usize;
    lines.push(Line::from(Span::styled(
        "\u{2500}".repeat(sep_width),
        Style::default().fg(theme.text_muted),
    )));

    let label_style = Style::default().fg(theme.text_muted);
    let value_style = Style::default().fg(theme.text_primary);
    lines.push(Line::from(vec![
        Span::styled("duration   ", label_style),
        Span::styled(format_duration_ms(entry.duration_ms), value_style),
    ]));
    lines.push(Line::from(vec![
        Span::styled("rows       ", label_style),
        Span::styled(entry.row_count.to_string(), value_style),
    ]));
    lines.push(Line::from(vec![
        Span::styled("executed   ", label_style),
        Span::styled(
            format_full_timestamp(&entry.executed_at, app.display_zone),
            value_style,
        ),
    ]));

    lines.push(Line::default());

    for query_line in entry.query.lines() {
        lines.push(highlighter.highlight_line(query_line));
    }

    let p = Paragraph::new(lines).wrap(Wrap { trim: false });
    frame.render_widget(p, area);
}

fn format_duration_ms(ms: u64) -> String {
    if ms >= 60_000 {
        format!("{}m {}s", ms / 60_000, (ms % 60_000) / 1000)
    } else if ms >= 1000 {
        format!("{}.{}s", ms / 1000, (ms % 1000) / 100)
    } else {
        format!("{ms}ms")
    }
}

fn format_full_timestamp(wire: &str, zone: DisplayZone) -> String {
    present_human(wire, zone).unwrap_or_else(|| sanitize_display_text(wire))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_ms_formatting() {
        for (ms, expected) in [
            (0, "0ms"),
            (42, "42ms"),
            (999, "999ms"),
            (1000, "1.0s"),
            (1200, "1.2s"),
            (59_999, "59.9s"),
            (60_000, "1m 0s"),
            (90_000, "1m 30s"),
            (150_000, "2m 30s"),
        ] {
            assert_eq!(format_duration_ms(ms), expected, "{ms}");
        }
    }

    #[test]
    fn full_timestamp_formatting() {
        for (wire, tz, expected) in [
            ("2026-03-18T14:30:00Z", "UTC", "2026-03-18 14:30:00 +00:00"),
            (
                "2026-03-18T14:30:00Z",
                "+05:30",
                "2026-03-18 20:00:00 +05:30",
            ),
            (
                "2026-03-18T14:30:00.123456Z",
                "+05:30",
                "2026-03-18 20:00:00.123456 +05:30",
            ),
            (
                "2026-03-18T14:30:00.123456Z",
                "UTC",
                "2026-03-18 14:30:00.123456 +00:00",
            ),
            ("garbage", "+05:30", "garbage"),
            ("2026-03-18\u{202E}Z", "UTC", "2026-03-18\u{FFFD}Z"),
        ] {
            let zone: DisplayZone = tz.parse().unwrap();
            assert_eq!(format_full_timestamp(wire, zone), expected, "{wire} ({tz})");
        }
    }
}
