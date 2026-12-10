//! The first-run choice of the connection mode, shown by `run` before the chat when relay.json has no `mode` yet.
//! Two choices: 1 = local (same network), 2 = Supabase (register and connect). Digits, Up/Down or Tab and Enter pick;
//! Ctrl+Q asks, then y quits. Local is saved at once. Supabase opens the settings screen, and only a saved, complete setting starts the chat.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::io::{self, Stdout};
use std::path::Path;
use std::time::{Duration, Instant};
use talk_core::relay_settings::{self, Mode};
use talk_core::t;
use crate::extend::frame::{classic, paint, Frame, Row, Tone};

/// Without a choice within this time the chat starts in Local mode, and nothing is saved.
pub const TIMEOUT: Duration = Duration::from_secs(30);

pub struct Chooser {
    pub selected: Mode,
    /// When the default starts. None once a key was pressed: then the user chooses.
    deadline: Option<Instant>,
    /// The last frame drawn, so an unchanged screen is not drawn again.
    drawn: Frame,
    /// Ctrl+Q asked "quit?"; the next key answers (y leaves, anything else stays).
    quit_asked: bool,
}

impl Chooser {
    pub fn new(now: Instant) -> Chooser {
        Chooser { selected: Mode::Local, deadline: Some(now + TIMEOUT), drawn: Frame::default(), quit_asked: false }
    }
}

/// True when the time is up and no key was pressed.
pub fn timed_out(chooser: &Chooser, now: Instant) -> bool {
    chooser.deadline.is_some_and(|deadline| now >= deadline)
}

/// Whole seconds left (rounded up) while the timer runs; None once it has stopped.
pub fn remaining(chooser: &Chooser, now: Instant) -> Option<u64> {
    chooser.deadline.map(|deadline| deadline.saturating_duration_since(now).as_secs_f64().ceil() as u64)
}

pub enum Step {
    Stay,
    Pick(Mode),
    /// F3: switch the language (the caller saves it and redraws).
    Language,
    Quit,
}

pub fn on_key(chooser: &mut Chooser, key: KeyEvent) -> Step {
    // Ctrl+Q asked "quit?": only y leaves, and any other key cancels without being used.
    if chooser.quit_asked {
        chooser.quit_asked = false;
        return if key.code == KeyCode::Char('y') { Step::Quit } else { Step::Stay };
    }
    // Any key stops the timer: the user is choosing now.
    chooser.deadline = None;
    match key.code {
        KeyCode::Char('q') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            chooser.quit_asked = true;
            Step::Stay
        }
        KeyCode::Char('1') => Step::Pick(Mode::Local),
        KeyCode::Char('2') => Step::Pick(Mode::Supabase),
        KeyCode::Up | KeyCode::Down | KeyCode::Tab => {
            chooser.selected = match chooser.selected {
                Mode::Local => Mode::Supabase,
                Mode::Supabase => Mode::Local,
            };
            Step::Stay
        }
        KeyCode::Enter => Step::Pick(chooser.selected),
        KeyCode::F(3) => Step::Language,
        _ => Step::Stay,
    }
}

/// The Local choice: write `mode` = local and keep every other saved value.
pub fn save_local(state: &Path) -> Result<(), String> {
    let mut settings = relay_settings::load_saved(state);
    settings.mode = Mode::Local;
    relay_settings::save(state, &settings)
}

pub fn render(out: &mut Stdout, chooser: &mut Chooser, remaining: Option<u64>, width: usize, rows: usize) -> io::Result<()> {
    let body = body(chooser, remaining);
    let frame = classic(body, &t("tui.first_run.keys", &[]), "", width, rows);
    paint(out, width, rows, frame, &mut chooser.drawn)
}

/// The rows of the choice screen. The LAN hint says why BASE STATION is picked: nothing is found before the mode is saved.
fn body(chooser: &Chooser, remaining: Option<u64>) -> Vec<Row> {
    // A text menu: the selected item is bright and marked with ▶; the other item is body text.
    let item = |mode: Mode, number: u8, name: &str, hint: &str| -> Vec<Row> {
        let selected = chooser.selected == mode;
        let marker = if selected { "▶ " } else { "  " };
        let tone = if selected { Tone::Title } else { Tone::Text };
        vec![vec![(format!("{marker}{number:02}. {name}"), tone)], vec![(format!("     {hint}"), Tone::Dim)]]
    };
    let mut body: Vec<Row> = vec![vec![(t("mode.first_run_title", &[]), Tone::Title)], vec![]];
    body.extend(item(Mode::Local, 1, &t("mode.local", &[]), &t("mode.hint_local", &[])));
    body.push(vec![]);
    body.extend(item(Mode::Supabase, 2, &t("mode.supabase", &[]), &t("mode.hint_supabase", &[])));
    body.push(vec![]);
    body.push(vec![(t("first.lan_hint", &[]), Tone::Dim)]);
    body.push(vec![]);
    if chooser.quit_asked {
        body.push(vec![(t("quit.confirm", &[]), Tone::Title)]);
    }
    if let Some(seconds) = remaining {
        body.push(vec![(t("mode.timeout_hint", &[("n", &seconds.to_string())]), Tone::Dim)]);
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;

    fn press(chooser: &mut Chooser, code: KeyCode) -> Step {
        on_key(chooser, KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn digits_pick_and_enter_picks_the_highlighted_one() {
        let mut chooser = Chooser::new(Instant::now());
        assert!(matches!(press(&mut chooser, KeyCode::Char('1')), Step::Pick(Mode::Local)));
        assert!(matches!(press(&mut chooser, KeyCode::Char('2')), Step::Pick(Mode::Supabase)));
        assert!(matches!(press(&mut chooser, KeyCode::Enter), Step::Pick(Mode::Local)), "Local is highlighted first");
        press(&mut chooser, KeyCode::Down);
        assert!(matches!(press(&mut chooser, KeyCode::Enter), Step::Pick(Mode::Supabase)));
    }

    #[test]
    fn escape_and_ctrl_c_do_not_quit_and_ctrl_q_asks_first() {
        let mut chooser = Chooser::new(Instant::now());
        assert!(matches!(press(&mut chooser, KeyCode::Esc), Step::Stay), "Esc does not quit the first run");
        assert!(matches!(on_key(&mut chooser, KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)), Step::Stay));
        assert!(matches!(on_key(&mut chooser, KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)), Step::Stay));
        assert!(matches!(press(&mut chooser, KeyCode::Char('x')), Step::Stay), "any other key cancels the question");
        assert!(!chooser.quit_asked);
        on_key(&mut chooser, KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL));
        assert!(matches!(press(&mut chooser, KeyCode::Char('y')), Step::Quit));
    }

    #[test]
    fn the_first_screen_says_that_base_station_finds_the_lan_peers() {
        let chooser = Chooser::new(Instant::now());
        let rows: Vec<String> = body(&chooser, None).iter().map(|row| row.iter().map(|(text, _)| text.as_str()).collect::<String>()).collect();
        assert!(rows.iter().any(|row| row == &t("first.lan_hint", &[])), "{rows:?}");
    }

    #[test]
    fn f3_asks_for_a_language_switch_and_keeps_the_choice() {
        let mut chooser = Chooser::new(Instant::now());
        assert!(matches!(press(&mut chooser, KeyCode::F(3)), Step::Language));
        assert!(chooser.selected == Mode::Local, "F3 does not move the highlight");
    }

    #[test]
    fn the_local_choice_keeps_the_other_saved_values() {
        let dir = std::env::temp_dir().join(format!("herdr-talk-first-run-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(relay_settings::FILE), r#"{"url":"https://example.supabase.co","name":"Alice"}"#).unwrap();
        save_local(&dir).unwrap();
        let saved = relay_settings::load_saved(&dir);
        assert_eq!(saved.mode, Mode::Local);
        assert_eq!(saved.name, "Alice");
        assert!(!relay_settings::needs_first_run(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_timer_starts_the_default_after_thirty_seconds() {
        let start = Instant::now();
        let chooser = Chooser::new(start);
        assert!(!timed_out(&chooser, start + Duration::from_secs(29)));
        assert!(timed_out(&chooser, start + TIMEOUT));
        assert_eq!(remaining(&chooser, start + Duration::from_secs(29)), Some(1));
    }

    #[test]
    fn a_key_stops_the_timer_and_the_choice_waits() {
        let start = Instant::now();
        let mut chooser = Chooser::new(start);
        press(&mut chooser, KeyCode::Down);
        assert!(!timed_out(&chooser, start + TIMEOUT * 10), "no automatic start after a key");
        assert_eq!(remaining(&chooser, start), None);
    }
}
