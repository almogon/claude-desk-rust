//! Small selection popups (`/model`, `/effort`, `/resume`) drawn above the
//! prompt box, with the same look as the slash popup.

use egui::{Key, Modifiers, RichText, Ui};

use super::input::{plain_row, popup_frame};
use super::theme::muted_color;
use crate::history::HistoryEntry;
use crate::session::SessionKey;

/// What picking an item does.
pub enum PickerKind {
    /// Items are model names.
    Model,
    /// Items are effort levels.
    Effort,
    /// Items match these history entries.
    Resume(Vec<HistoryEntry>),
    /// Items match these indexes of `Session::rewind_points`.
    Rewind(Vec<usize>),
}

pub struct PickerItem {
    pub label: String,
    pub detail: String,
    /// Shown with a check mark (the current value).
    pub checked: bool,
}

pub struct Picker {
    pub key: SessionKey,
    pub kind: PickerKind,
    pub title: String,
    pub items: Vec<PickerItem>,
    pub selected: usize,
}

/// What the user did with the picker this frame.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    None,
    Chosen(usize),
    Cancel,
}

const DIGITS: [Key; 9] = [
    Key::Num1,
    Key::Num2,
    Key::Num3,
    Key::Num4,
    Key::Num5,
    Key::Num6,
    Key::Num7,
    Key::Num8,
    Key::Num9,
];

/// Drops digit characters typed this frame, so picking by number does not
/// type into the prompt box.
pub fn swallow_digit_text(i: &mut egui::InputState) {
    i.events
        .retain(|e| !matches!(e, egui::Event::Text(t) if t.chars().all(|c| c.is_ascii_digit())));
}

/// Draws the picker and handles its keys (arrows, Enter, Esc, 1-9).
pub fn show(ui: &mut Ui, p: &mut Picker) -> Outcome {
    let n = p.items.len();
    if n == 0 {
        return Outcome::Cancel;
    }
    p.selected = p.selected.min(n - 1);
    let mut out = Outcome::None;
    ui.input_mut(|i| {
        if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
            p.selected = (p.selected + 1) % n;
        }
        if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
            p.selected = (p.selected + n - 1) % n;
        }
        if i.consume_key(Modifiers::NONE, Key::Enter) {
            out = Outcome::Chosen(p.selected);
        }
        if i.consume_key(Modifiers::NONE, Key::Escape) {
            out = Outcome::Cancel;
        }
        for (idx, k) in DIGITS.into_iter().enumerate() {
            if idx < n && i.consume_key(Modifiers::NONE, k) {
                p.selected = idx;
                out = Outcome::Chosen(idx);
            }
        }
        swallow_digit_text(i);
    });
    let id = ui.make_persistent_id(("picker", p.key.0));
    popup_frame(ui, |ui| {
        ui.label(RichText::new(&p.title).color(muted_color()));
        for (i, item) in p.items.iter().enumerate() {
            let mut text = format!("{}. {}", i + 1, item.label);
            if item.checked {
                text.push_str(" ✔");
            }
            if !item.detail.is_empty() {
                text.push_str(&format!("  ·  {}", item.detail));
            }
            if plain_row(ui, &text, i == p.selected, id.with(i)) {
                out = Outcome::Chosen(i);
            }
        }
    });
    out
}
