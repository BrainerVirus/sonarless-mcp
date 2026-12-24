//! The interactive picker of `sonarless-mcp setup`.
use anyhow::Result;
use crossterm::cursor::{Hide, MoveToColumn, MoveUp, Show};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, read};
use crossterm::style::{Print, Stylize};
use crossterm::terminal::{Clear, ClearType, DisableLineWrap, EnableLineWrap, disable_raw_mode, enable_raw_mode};
use crossterm::{execute, queue};
use std::io::{Write, stdout};

/// One selectable row.
#[derive(Clone)]
pub struct Choice {
    pub label: &'static str,
    /// "detected", "already configured", "not installed"
    pub tag: &'static str,
    /// "Select all available" picks only these.
    pub available: bool,
    pub selected: bool,
}

/// The rows above the choices: select all available, clear all.
const SHORTCUTS: usize = 2;

struct Picker<'a> {
    heading: &'a str,
    choices: Vec<Choice>,
    /// 0 and 1 are the shortcut rows, the choices follow.
    cursor: usize,
}

enum Step {
    Continue,
    Done,
    Cancelled,
}

impl Picker<'_> {
    fn press(&mut self, key: KeyEvent) -> Step {
        if key.kind == KeyEventKind::Release {
            return Step::Continue;
        }
        if key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL {
            return Step::Cancelled;
        }
        if !key.modifiers.is_empty() {
            return Step::Continue;
        }
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Tab | KeyCode::Char('j') => {
                self.cursor = (self.cursor + 1).min(self.choices.len() + SHORTCUTS - 1);
            }
            KeyCode::Char(' ' | 'x') => self.toggle(self.cursor),
            KeyCode::Char('a') => self.toggle(0),
            KeyCode::Char('n') => self.toggle(1),
            KeyCode::Enter => {
                if self.cursor < SHORTCUTS {
                    self.toggle(self.cursor); // Enter on a shortcut row applies it first
                }
                return Step::Done;
            }
            KeyCode::Esc | KeyCode::Char('q') => return Step::Cancelled,
            _ => {}
        }
        Step::Continue
    }

    fn toggle(&mut self, row: usize) {
        match row {
            0 => self.choices.iter_mut().for_each(|c| c.selected = c.available),
            1 => self.choices.iter_mut().for_each(|c| c.selected = false),
            _ => self.choices[row - SHORTCUTS].selected ^= true,
        }
    }

    fn lines(&self) -> Vec<String> {
        let row = |i: usize, text: String| {
            if i == self.cursor {
                format!("{}{text}", "› ".blue().bold())
            } else {
                format!("  {text}")
            }
        };
        let mut out = vec![
            self.heading.bold().to_string(),
            String::new(),
            row(0, "Select all available".into()),
            row(1, "Clear all".into()),
            String::new(),
        ];
        for (i, c) in self.choices.iter().enumerate() {
            let mark = if c.selected {
                "[x]".green().to_string()
            } else {
                "[ ]".into()
            };
            let tag = format!(" · {}", c.tag);
            let tag = match c.tag {
                "detected" => tag.green(),
                "already configured" => tag.cyan(),
                _ => tag.dim(),
            };
            out.push(row(i + SHORTCUTS, format!("{mark} {}{tag}", c.label)));
        }
        out.push(String::new());
        out.push(
            "↑/↓ move · space toggle · a all · n none · enter confirm · esc cancel"
                .dim()
                .to_string(),
        );
        out
    }
}

/// The terminal in the picker's mode; dropping it restores the terminal.
struct Screen {
    /// The lines drawn, which the next frame replaces.
    drawn: u16,
}

impl Screen {
    fn open() -> Result<Self> {
        enable_raw_mode()?;
        let screen = Self { drawn: 0 };
        execute!(stdout(), Hide, DisableLineWrap)?;
        Ok(screen)
    }

    fn clear(&mut self, out: &mut impl Write) -> std::io::Result<()> {
        if self.drawn > 0 {
            queue!(out, MoveUp(self.drawn))?; // MoveUp(0) moves up one
        }
        self.drawn = 0;
        queue!(out, MoveToColumn(0), Clear(ClearType::FromCursorDown))
    }

    fn draw(&mut self, lines: &[String]) -> std::io::Result<()> {
        let mut out = stdout().lock();
        self.clear(&mut out)?;
        for line in lines {
            queue!(out, Print(line), Print("\r\n"))?;
            self.drawn += 1;
        }
        out.flush()
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let mut out = stdout().lock();
        let _ = self.clear(&mut out);
        let _ = execute!(out, EnableLineWrap, Show);
        let _ = disable_raw_mode();
    }
}

/// Shows the picker and returns which choices are selected; none if the user
/// cancelled.
pub fn multi_select(heading: &str, choices: Vec<Choice>) -> Result<Option<Vec<bool>>> {
    let mut picker = Picker {
        heading,
        choices,
        cursor: SHORTCUTS,
    };
    let mut screen = Screen::open()?;
    loop {
        screen.draw(&picker.lines())?;
        let step = match read()? {
            Event::Key(key) => picker.press(key),
            _ => Step::Continue,
        };
        match step {
            Step::Continue => {}
            Step::Done => return Ok(Some(picker.choices.iter().map(|c| c.selected).collect())),
            Step::Cancelled => return Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picker() -> Picker<'static> {
        let choice = |label, available| Choice {
            label,
            tag: if available { "detected" } else { "not installed" },
            available,
            selected: available,
        };
        Picker {
            heading: "Pick:",
            choices: vec![choice("claude", true), choice("cursor", true), choice("vscode", false)],
            cursor: SHORTCUTS,
        }
    }

    fn press(p: &mut Picker, keys: &[KeyCode]) -> Step {
        let mut last = Step::Continue;
        for key in keys {
            last = p.press(KeyEvent::new(*key, KeyModifiers::NONE));
        }
        last
    }

    fn selected(p: &Picker) -> Vec<&'static str> {
        p.choices.iter().filter(|c| c.selected).map(|c| c.label).collect()
    }

    #[test]
    fn rows_toggle_and_the_shortcuts_pick_what_is_available() {
        let mut p = picker();
        press(&mut p, &[KeyCode::Char(' ')]);
        assert_eq!(selected(&p), ["cursor"]);
        press(&mut p, &[KeyCode::Char('n')]);
        assert!(selected(&p).is_empty());
        press(&mut p, &[KeyCode::Char('a')]);
        assert_eq!(selected(&p), ["claude", "cursor"]);
        press(
            &mut p,
            &[KeyCode::Down, KeyCode::Tab, KeyCode::Down, KeyCode::Char('x')],
        );
        assert_eq!(selected(&p), ["claude", "cursor", "vscode"]);
    }

    #[test]
    fn enter_on_a_shortcut_row_applies_it() {
        let mut p = picker();
        assert!(matches!(press(&mut p, &[KeyCode::Up, KeyCode::Enter]), Step::Done));
        assert!(selected(&p).is_empty());
    }

    #[test]
    fn esc_and_ctrl_c_cancel_and_a_release_does_nothing() {
        assert!(matches!(press(&mut picker(), &[KeyCode::Esc]), Step::Cancelled));
        let mut p = picker();
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(matches!(p.press(ctrl_c), Step::Cancelled));
        let release = KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Release);
        assert!(matches!(p.press(release), Step::Continue));
    }
}
