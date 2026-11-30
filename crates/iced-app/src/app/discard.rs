use std::time::{Duration, Instant};
use iced::keyboard::key::Named;
use utterlane_desktop::settings::DiscardKey;

pub(super) fn named(key: DiscardKey) -> Option<Named> {
    match key {
        DiscardKey::Off => None,
        DiscardKey::Escape => Some(Named::Escape),
        DiscardKey::F8 => Some(Named::F8),
        DiscardKey::F9 => Some(Named::F9),
        DiscardKey::F10 => Some(Named::F10),
        DiscardKey::F11 => Some(Named::F11),
    }
}

#[cfg(windows)]
pub(super) fn virtual_key(key: DiscardKey) -> Option<u16> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_F8, VK_F9, VK_F10, VK_F11};
    match key {
        DiscardKey::Off => None,
        DiscardKey::Escape => Some(VK_ESCAPE),
        DiscardKey::F8 => Some(VK_F8),
        DiscardKey::F9 => Some(VK_F9),
        DiscardKey::F10 => Some(VK_F10),
        DiscardKey::F11 => Some(VK_F11),
    }
}

pub(super) const CONFIRM_FOR: Duration = Duration::from_secs(2);
const MIN_VISIBLE: Duration = Duration::from_millis(100);

#[derive(Default)]
pub(super) struct Confirmation(Option<Prompt>);

struct Prompt {
    generation: u32,
    deadline: Instant,
    confirm_after: Instant,
}

impl Confirmation {
    pub(super) fn press(&mut self, generation: u32, at: Instant, received: Instant) -> bool {
        if let Some(prompt) = &self.0
            && prompt.generation == generation && received < prompt.deadline
        {
            if at < prompt.confirm_after {
                return false;
            }
            self.clear();
            return true;
        }
        // Expire from the first keypress, but give the UI time to show the warning before accepting any later input.
        self.0 = Some(Prompt {
            generation,
            deadline: at + CONFIRM_FOR,
            confirm_after: received + MIN_VISIBLE,
        });
        false
    }

    pub(super) fn clear(&mut self) {
        self.0 = None;
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.0.as_ref().map(|prompt| prompt.deadline)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_second_press_in_time_for_the_same_take_confirms() {
        let now = Instant::now();
        let mut state = Confirmation::default();
        let mut press = |generation, milliseconds| {
            let at = now + Duration::from_millis(milliseconds);
            state.press(generation, at, at)
        };
        assert!(!press(1, 0));
        assert!(!press(2, 300));
        assert!(!press(2, 3000));
        assert!(!press(2, 3030));
        assert!(press(2, 3200));
        assert!(state.deadline().is_none());
    }
}
