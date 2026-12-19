//! ANSI / 256-color / TrueColor VT100 terminal screen buffer (`vt100::Parser`)
//! with span-coalesced GPU rendering rows, keyboard sequence encoding, and an
//! offline interactive showcase shell.

use gpui_kit::{Hsla, rgb};

/// One contiguous styled text run on a rendered terminal row.
#[derive(Clone, Debug, PartialEq)]
pub struct StyledTermSpan {
    pub text: String,
    pub fg: Option<Hsla>,
    pub bg: Option<Hsla>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub is_cursor: bool,
}

/// Pure-Rust VT100/ANSI screen state backing each `TerminalPanel` instance.
pub struct TerminalEmulator {
    parser: vt100::Parser,
    rows: u16,
    cols: u16,
    demo_line_buf: String,
}

impl TerminalEmulator {
    pub fn new(rows: u16, cols: u16, scrollback_len: usize) -> Self {
        Self {
            parser: vt100::Parser::new(rows, cols, scrollback_len),
            rows,
            cols,
            demo_line_buf: String::new(),
        }
    }

    pub fn size(&self) -> (u16, u16) {
        (self.rows, self.cols)
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let rows = rows.max(4);
        let cols = cols.max(20);
        if (self.rows, self.cols) != (rows, cols) {
            self.rows = rows;
            self.cols = cols;
            self.parser.set_size(rows, cols);
        }
    }

    pub fn scrollback(&self) -> usize {
        self.parser.screen().scrollback()
    }

    pub fn set_scrollback(&mut self, rows: usize) {
        self.parser.set_scrollback(rows);
    }

    pub fn feed_bytes(&mut self, bytes: &[u8]) {
        self.parser.process(bytes);
    }

    pub fn cursor_position(&self) -> (u16, u16) {
        self.parser.screen().cursor_position()
    }

    pub fn plain_contents(&self) -> String {
        self.parser.screen().contents()
    }

    /// Projects the visible VT100 grid into coalesced styled runs per row so GPUI
    /// paints 10–30 text runs per frame instead of thousands of 1-cell elements.
    pub fn render_styled_rows(&self, show_cursor: bool) -> Vec<Vec<StyledTermSpan>> {
        let screen = self.parser.screen();
        let (cur_row, cur_col) = screen.cursor_position();
        let cursor_visible = show_cursor && !screen.hide_cursor() && screen.scrollback() == 0;

        let mut lines = Vec::with_capacity(self.rows as usize);
        for r in 0..self.rows {
            let mut spans: Vec<StyledTermSpan> = Vec::new();
            let mut c = 0u16;
            while c < self.cols {
                let Some(cell) = screen.cell(r, c) else {
                    c += 1;
                    continue;
                };
                if cell.is_wide_continuation() {
                    c += 1;
                    continue;
                }
                let is_cur = cursor_visible && r == cur_row && c == cur_col;
                let mut ch = cell.contents();
                if ch.is_empty() {
                    ch = " ".to_owned();
                }

                let mut fg = vt_color_to_hsla(cell.fgcolor(), true);
                let mut bg = vt_color_to_hsla(cell.bgcolor(), false);
                if cell.inverse() {
                    std::mem::swap(&mut fg, &mut bg);
                }

                if let Some(last) = spans.last_mut()
                    && !last.is_cursor
                    && !is_cur
                    && last.fg == fg
                    && last.bg == bg
                    && last.bold == cell.bold()
                    && last.italic == cell.italic()
                    && last.underline == cell.underline()
                {
                    last.text.push_str(&ch);
                } else {
                    spans.push(StyledTermSpan {
                        text: ch,
                        fg,
                        bg,
                        bold: cell.bold(),
                        italic: cell.italic(),
                        underline: cell.underline(),
                        is_cursor: is_cur,
                    });
                }
                c += 1;
            }

            // Trim trailing unstyled whitespace unless the cursor sits in it
            if let Some(last) = spans.last_mut()
                && !last.is_cursor
                && last.bg.is_none()
                && !last.underline
            {
                let trimmed = last.text.trim_end_matches(' ');
                if trimmed.is_empty() {
                    spans.pop();
                } else {
                    last.text.truncate(trimmed.len());
                }
            }
            lines.push(spans);
        }
        lines
    }

    /// Processes local demo keystrokes when `soramuxd` `/ws/pty` is offline so the
    /// user can interactively test ANSI colors, multi-window status, and commands.
    pub fn handle_demo_input(
        &mut self,
        panel_key: &str,
        bytes: &[u8],
        windows_summary: &str,
        git_branch: &str,
    ) {
        self.set_scrollback(0);
        for &b in bytes {
            match b {
                b'\r' | b'\n' => {
                    self.feed_bytes(b"\r\n");
                    let cmd = self.demo_line_buf.trim().to_owned();
                    self.demo_line_buf.clear();
                    self.execute_demo_command(panel_key, &cmd, windows_summary, git_branch);
                    self.feed_bytes(
                        b"\x1b[1;34msoramux@worktree\x1b[0m:\x1b[1;35m~/soramux\x1b[0m$ ",
                    );
                }
                0x7f | 0x08 => {
                    if self.demo_line_buf.pop().is_some() {
                        self.feed_bytes(b"\x08 \x08");
                    }
                }
                0x03 => {
                    self.demo_line_buf.clear();
                    self.feed_bytes(
                        b"^C\r\n\x1b[1;34msoramux@worktree\x1b[0m:\x1b[1;35m~/soramux\x1b[0m$ ",
                    );
                }
                0x0c => {
                    self.demo_line_buf.clear();
                    self.feed_bytes(b"\x1b[2J\x1b[H\x1b[1;34msoramux@worktree\x1b[0m:\x1b[1;35m~/soramux\x1b[0m$ ");
                }
                0x20..=0x7e => {
                    self.demo_line_buf.push(b as char);
                    self.feed_bytes(&[b]);
                }
                _ => {}
            }
        }
    }

    fn execute_demo_command(
        &mut self,
        panel_key: &str,
        cmd: &str,
        windows_summary: &str,
        git_branch: &str,
    ) {
        match cmd {
            "" => {}
            "help" => {
                self.feed_bytes(
                    concat!(
                        "Available showcase PTY commands:\r\n",
                        "  \x1b[1;32mstatus\x1b[0m   — Show zero-port UDS transport & panel slot metadata\r\n",
                        "  \x1b[1;32mwindows\x1b[0m  — List live GPUI OS windows and hosted DockArea panels\r\n",
                        "  \x1b[1;32mgit diff\x1b[0m — Print colorized worktree diff summary\r\n",
                        "  \x1b[1;32mcolors\x1b[0m   — Render 16-color + 24-bit TrueColor ANSI bar\r\n",
                        "  \x1b[1;32mclear\x1b[0m    — Clear VT100 screen\r\n",
                    )
                    .as_bytes(),
                );
            }
            "status" => {
                let msg = format!(
                    "\x1b[1;36mPanel\x1b[0m: `{panel_key}` · \x1b[1;36mBranch\x1b[0m: `{git_branch}` · \x1b[32m0 TCP ports listening\x1b[0m\r\n"
                );
                self.feed_bytes(msg.as_bytes());
            }
            "windows" => {
                let msg = format!("\x1b[1;33mActive GPUI Windows\x1b[0m:\r\n{windows_summary}\r\n");
                self.feed_bytes(msg.as_bytes());
            }
            "git diff" => {
                self.feed_bytes(
                    concat!(
                        "\x1b[1mdiff --git a/crates/soramux-daemon/src/actors/session.rs b/crates/soramux-daemon/src/actors/session.rs\x1b[0m\r\n",
                        "\x1b[31m-    candidate_paths.iter().all(|p| permission_path_inside(worktree_root, p))\x1b[0m\r\n",
                        "\x1b[32m+    !is_shell_execution && !candidate_paths.is_empty() && canonical_all_inside\x1b[0m\r\n",
                    )
                    .as_bytes(),
                );
            }
            "colors" => {
                let mut bar = String::from("ANSI 16: ");
                for code in 30..=37 {
                    bar.push_str(&format!("\x1b[1;{code}m██\x1b[0m"));
                }
                bar.push_str("  TrueColor: ");
                for step in (0..16).map(|i| i * 16) {
                    let r = 255 - step;
                    let g = 90 + (step / 2);
                    let b = step;
                    bar.push_str(&format!("\x1b[38;2;{r};{g};{b}m▰\x1b[0m"));
                }
                bar.push_str("\r\n");
                self.feed_bytes(bar.as_bytes());
            }
            "clear" => {
                self.feed_bytes(b"\x1b[2J\x1b[H");
            }
            other => {
                let msg = format!(
                    "\x1b[90m[showcase-pty:{panel_key}]\x1b[0m executed `{other}` (start `soramuxd` for live `/ws/pty` shell)\r\n"
                );
                self.feed_bytes(msg.as_bytes());
            }
        }
    }
}

/// Encodes a GPUI `Keystroke` (`key` + modifiers + `key_char`) into xterm PTY bytes.
pub fn encode_keystroke_to_pty(
    key: &str,
    key_char: Option<&str>,
    control: bool,
    alt: bool,
    shift: bool,
) -> Option<Vec<u8>> {
    if control && !alt && key.len() == 1 {
        let ch = key.as_bytes()[0].to_ascii_lowercase();
        if ch.is_ascii_lowercase() {
            return Some(vec![ch - b'a' + 1]);
        }
    }

    let seq: &[u8] = match key {
        "enter" => b"\r",
        "backspace" => &[0x7f],
        "tab" => {
            if shift {
                b"\x1b[Z"
            } else {
                b"\t"
            }
        }
        "escape" => b"\x1b",
        "up" => b"\x1b[A",
        "down" => b"\x1b[B",
        "right" => b"\x1b[C",
        "left" => b"\x1b[D",
        "home" => b"\x1b[H",
        "end" => b"\x1b[F",
        "pageup" => b"\x1b[5~",
        "pagedown" => b"\x1b[6~",
        "delete" => b"\x1b[3~",
        "space" => b" ",
        _ => {
            if let Some(kc) = key_char
                && !kc.is_empty()
                && !control
            {
                let mut out = Vec::with_capacity(kc.len() + 1);
                if alt {
                    out.push(0x1b);
                }
                out.extend_from_slice(kc.as_bytes());
                return Some(out);
            }
            if key.len() == 1 && !control {
                let mut out = Vec::with_capacity(2);
                if alt {
                    out.push(0x1b);
                }
                let b = key.as_bytes()[0];
                out.push(if shift { b.to_ascii_uppercase() } else { b });
                return Some(out);
            }
            return None;
        }
    };
    Some(seq.to_vec())
}

fn vt_color_to_hsla(color: vt100::Color, is_fg: bool) -> Option<Hsla> {
    match color {
        vt100::Color::Default => None,
        vt100::Color::Idx(idx) => Some(ansi_idx_to_hsla(idx, is_fg)),
        vt100::Color::Rgb(r, g, b) => {
            let hex = ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
            Some(rgb(hex).into())
        }
    }
}

fn ansi_idx_to_hsla(idx: u8, _is_fg: bool) -> Hsla {
    const ANSI_16: [u32; 16] = [
        0x1e222a, // 0 black
        0xe06c75, // 1 red
        0x98c379, // 2 green
        0xe5c07b, // 3 yellow
        0x61afef, // 4 blue
        0xc678dd, // 5 magenta
        0x56b6c2, // 6 cyan
        0xabb2bf, // 7 white
        0x5c6370, // 8 bright black
        0xff7b86, // 9 bright red
        0xb5e890, // 10 bright green
        0xf2d48f, // 11 bright yellow
        0x7cc4ff, // 12 bright blue
        0xd996f0, // 13 bright magenta
        0x70d6e3, // 14 bright cyan
        0xffffff, // 15 bright white
    ];

    if (idx as usize) < ANSI_16.len() {
        return rgb(ANSI_16[idx as usize]).into();
    }
    if (16..=231).contains(&idx) {
        let n = idx - 16;
        let r = (n / 36) % 6;
        let g = (n / 6) % 6;
        let b = n % 6;
        let conv = |v: u8| if v == 0 { 0u32 } else { 55 + (v as u32) * 40 };
        let hex = (conv(r) << 16) | (conv(g) << 8) | conv(b);
        return rgb(hex).into();
    }
    let gray = 8 + ((idx - 232) as u32) * 10;
    let hex = (gray << 16) | (gray << 8) | gray;
    rgb(hex).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processes_ansi_colors_cursor_and_demo_shell_commands() {
        let mut term = TerminalEmulator::new(12, 80, 200);
        term.feed_bytes(b"\x1b[1;32mREADY\x1b[0m \x1b[38;2;255;128;0mTRUECOLOR\x1b[0m\r\n$ ");
        assert!(term.plain_contents().contains("READY TRUECOLOR"));

        let rows = term.render_styled_rows(true);
        assert!(!rows[0].is_empty());
        assert!(rows[0][0].bold);
        assert!(rows[0][0].fg.is_some());

        term.handle_demo_input(
            "terminal:2",
            b"status\r",
            "  - main [transcript]",
            "feat/gpui",
        );
        assert!(term.plain_contents().contains("terminal:2"));
        assert!(term.plain_contents().contains("feat/gpui"));

        assert_eq!(
            encode_keystroke_to_pty("c", None, true, false, false),
            Some(vec![0x03])
        );
    }
}
