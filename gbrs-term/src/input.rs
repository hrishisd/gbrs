//! Keyboard input: which key does what, and which Game Boy buttons are held right now.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use enumset::EnumSet;
use gbrs::joypad::Button;

/// Without key release events, a key counts as held this long after its first press.
/// This bridges the operating system's delay before auto-repeat starts (X11 defaults to
/// 660 ms, macOS and Windows to less).
pub const FIRST_PRESS_HOLD: Duration = Duration::from_millis(700);
/// ...and this long after each auto-repeat. Repeats arrive every 30-100 ms, so a gap longer
/// than this means the key was let go.
pub const REPEAT_HOLD: Duration = Duration::from_millis(150);

#[derive(Debug, PartialEq)]
pub enum Action {
    Button(Button),
    SaveState,
    FastForward,
    Quit,
}

pub fn action_for(key: &KeyEvent) -> Option<Action> {
    let action = match key.code {
        KeyCode::Up => Action::Button(Button::Up),
        KeyCode::Down => Action::Button(Button::Down),
        KeyCode::Left => Action::Button(Button::Left),
        KeyCode::Right => Action::Button(Button::Right),
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => Action::Quit,
        KeyCode::Char('x' | 'X') => Action::Button(Button::A),
        KeyCode::Char('z' | 'Z') => Action::Button(Button::B),
        KeyCode::Enter => Action::Button(Button::Start),
        KeyCode::Backspace => Action::Button(Button::Select),
        KeyCode::Char('s' | 'S') => Action::SaveState,
        KeyCode::Char('f' | 'F') => Action::FastForward,
        KeyCode::Esc => Action::Quit,
        _ => return None,
    };
    Some(action)
}

/// Tracks which buttons are held.
///
/// Terminals that speak the kitty keyboard protocol report when a key is released. Other
/// terminals only send a press followed by auto-repeats while the key is down, so there a
/// key counts as held until its repeats stop (see `FIRST_PRESS_HOLD` and `REPEAT_HOLD`).
pub struct HeldKeys {
    has_release_events: bool,
    /// Each held button, with the time it counts as released (`None`: when released).
    held: Vec<(Button, Option<Instant>)>,
}

impl HeldKeys {
    pub fn new(has_release_events: bool) -> Self {
        HeldKeys {
            has_release_events,
            held: Vec::new(),
        }
    }

    pub fn key_event(&mut self, button: Button, kind: KeyEventKind, now: Instant) {
        let was_held = self.pressed(now).contains(button);
        self.held.retain(|&(b, _)| b != button);
        if kind == KeyEventKind::Release {
            return;
        }
        let until = if self.has_release_events {
            None
        } else if was_held {
            Some(now + REPEAT_HOLD)
        } else {
            Some(now + FIRST_PRESS_HOLD)
        };
        self.held.push((button, until));
    }

    pub fn release_all(&mut self) {
        self.held.clear();
    }

    pub fn pressed(&mut self, now: Instant) -> EnumSet<Button> {
        self.held
            .retain(|&(_, until)| until.is_none_or(|until| now < until));
        self.held.iter().map(|&(button, _)| button).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use KeyEventKind::{Press, Release, Repeat};

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn keys_map_like_the_sdl_frontend() {
        let key = |code| action_for(&KeyEvent::new(code, KeyModifiers::NONE));
        assert_eq!(key(KeyCode::Char('x')), Some(Action::Button(Button::A)));
        assert_eq!(key(KeyCode::Char('Z')), Some(Action::Button(Button::B)));
        assert_eq!(key(KeyCode::Enter), Some(Action::Button(Button::Start)));
        assert_eq!(
            key(KeyCode::Backspace),
            Some(Action::Button(Button::Select))
        );
        assert_eq!(key(KeyCode::Left), Some(Action::Button(Button::Left)));
        assert_eq!(key(KeyCode::Esc), Some(Action::Quit));
        assert_eq!(key(KeyCode::Char('f')), Some(Action::FastForward));
        assert_eq!(key(KeyCode::Char('c')), None);
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(action_for(&ctrl_c), Some(Action::Quit));
    }

    #[test]
    fn with_release_events_keys_are_held_until_released() {
        let t0 = Instant::now();
        let mut keys = HeldKeys::new(true);
        keys.key_event(Button::A, Press, t0);
        keys.key_event(Button::Right, Press, t0);
        assert_eq!(keys.pressed(t0 + ms(5000)), Button::A | Button::Right);
        keys.key_event(Button::A, Release, t0 + ms(5000));
        assert_eq!(keys.pressed(t0 + ms(5000)), EnumSet::only(Button::Right));
    }

    #[test]
    fn without_release_events_a_tap_is_held_briefly() {
        let t0 = Instant::now();
        let mut keys = HeldKeys::new(false);
        keys.key_event(Button::A, Press, t0);
        assert!(keys
            .pressed(t0 + FIRST_PRESS_HOLD - ms(1))
            .contains(Button::A));
        assert!(keys.pressed(t0 + FIRST_PRESS_HOLD).is_empty());
    }

    #[test]
    fn without_release_events_auto_repeat_keeps_a_key_held() {
        let t0 = Instant::now();
        let mut keys = HeldKeys::new(false);
        // Press, then the OS starts repeating after 650 ms, every 50 ms, until 1000 ms.
        keys.key_event(Button::Up, Press, t0);
        let mut t = t0 + ms(650);
        while t <= t0 + ms(1000) {
            assert!(
                keys.pressed(t).contains(Button::Up),
                "dropped at {:?}",
                t - t0
            );
            // Legacy terminals report repeats as presses.
            keys.key_event(Button::Up, Press, t);
            t += ms(50);
        }
        // Released after the last repeat at 1000 ms, once REPEAT_HOLD has passed.
        assert!(keys
            .pressed(t0 + ms(1000) + REPEAT_HOLD - ms(1))
            .contains(Button::Up));
        assert!(keys.pressed(t0 + ms(1000) + REPEAT_HOLD).is_empty());
    }

    #[test]
    fn a_new_press_after_release_gets_the_long_hold_again() {
        let t0 = Instant::now();
        let mut keys = HeldKeys::new(false);
        keys.key_event(Button::B, Repeat, t0);
        let later = t0 + ms(2000);
        keys.key_event(Button::B, Press, later);
        assert!(keys
            .pressed(later + FIRST_PRESS_HOLD - ms(1))
            .contains(Button::B));
    }

    #[test]
    fn release_all_clears_everything() {
        let t0 = Instant::now();
        let mut keys = HeldKeys::new(true);
        keys.key_event(Button::Start, Press, t0);
        keys.release_all();
        assert!(keys.pressed(t0).is_empty());
    }
}
