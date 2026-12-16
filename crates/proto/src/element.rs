//! Element snapshots: the structured view of a window that replaces pixels.

use alloc::{string::String, vec::Vec};

use serde::{Deserialize, Serialize};

use crate::{ElementIndex, Nanos, Rect};

/// What kind of control an element is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// A push button.
    Button,
    /// A hyperlink.
    Link,
    /// A single-line text field.
    TextField,
    /// A multi-line text area.
    TextArea,
    /// A password field. Its value is never read.
    SecureTextField,
    /// A check box or switch.
    CheckBox,
    /// A radio button.
    RadioButton,
    /// A pop-up or pull-down button.
    PopUpButton,
    /// A combo box.
    ComboBox,
    /// A button that opens a menu.
    MenuButton,
    /// An item in a menu.
    MenuItem,
    /// A tab in a tab bar.
    Tab,
    /// A slider.
    Slider,
    /// A disclosure triangle.
    Disclosure,
    /// Text that is not editable.
    StaticText,
    /// A heading.
    Heading,
    /// An image.
    Image,
    /// A row in a list, table or outline.
    Row,
    /// A cell in a table.
    Cell,
    /// A container with no behaviour of its own.
    Group,
    /// Anything else.
    Other,
}

impl Role {
    /// The short name used when a snapshot is rendered for the planner.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Button => "button",
            Self::Link => "link",
            Self::TextField => "textfield",
            Self::TextArea => "textarea",
            Self::SecureTextField => "password",
            Self::CheckBox => "checkbox",
            Self::RadioButton => "radio",
            Self::PopUpButton => "popup",
            Self::ComboBox => "combobox",
            Self::MenuButton => "menubutton",
            Self::MenuItem => "menuitem",
            Self::Tab => "tab",
            Self::Slider => "slider",
            Self::Disclosure => "disclosure",
            Self::StaticText => "text",
            Self::Heading => "heading",
            Self::Image => "image",
            Self::Row => "row",
            Self::Cell => "cell",
            Self::Group => "group",
            Self::Other => "other",
        }
    }

    /// Whether the user can act on this kind of element.
    #[must_use]
    pub const fn is_actionable(self) -> bool {
        match self {
            Self::Button
            | Self::Link
            | Self::TextField
            | Self::TextArea
            | Self::SecureTextField
            | Self::CheckBox
            | Self::RadioButton
            | Self::PopUpButton
            | Self::ComboBox
            | Self::MenuButton
            | Self::MenuItem
            | Self::Tab
            | Self::Slider
            | Self::Disclosure => true,
            Self::StaticText
            | Self::Heading
            | Self::Image
            | Self::Row
            | Self::Cell
            | Self::Group
            | Self::Other => false,
        }
    }

    /// Whether this kind of element holds text the user can edit.
    #[must_use]
    pub const fn is_text_input(self) -> bool {
        matches!(
            self,
            Self::TextField | Self::TextArea | Self::SecureTextField | Self::ComboBox
        )
    }
}

/// One element of a window, as the planner sees it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Element {
    /// The number the planner uses to refer to this element.
    pub index: ElementIndex,
    /// Nesting depth below the window, for indentation.
    pub depth: u16,
    /// What kind of control this is.
    pub role: Role,
    /// The best human-readable name available (title, description or placeholder).
    pub label: String,
    /// Current value, for controls that have one. Never set for password fields.
    pub value: Option<String>,
    /// Position on screen, when the element reports one.
    pub frame: Option<Rect>,
    /// Whether the element accepts input.
    pub enabled: bool,
    /// Whether the element has keyboard focus.
    pub focused: bool,
}

/// Why a snapshot stopped before visiting the whole window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Truncation {
    /// The element limit was reached.
    ElementLimit,
    /// The time budget ran out.
    TimeBudget,
    /// Parts of the window could not be read; the walk went on without them.
    Unreadable,
}

/// What a snapshot cost to take.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotStats {
    /// Nodes of the accessibility tree that were read, kept or not.
    pub nodes_visited: u32,
    /// Round trips made to the target application.
    pub round_trips: u32,
    /// Wall-clock time spent, in microseconds.
    pub elapsed_micros: u64,
    /// Set when the walk stopped early or left parts of the window out.
    pub truncated: Option<Truncation>,
    /// Parts of the window that could not be read, each left out with
    /// everything inside it. Readings recorded before this was counted have none.
    #[serde(default)]
    pub unreadable: u32,
}

/// The structured contents of one window at one moment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    /// Increases with every snapshot in a session. Actions that name an
    /// element are only valid against the snapshot they were planned from.
    pub id: u64,
    /// When the snapshot was completed.
    pub taken_at: Nanos,
    /// Process identifier of the application.
    pub pid: i32,
    /// Title of the window.
    pub window_title: String,
    /// Position of the window on screen.
    pub window_frame: Option<Rect>,
    /// The elements, in reading order. `elements[i].index` is `i + 1`.
    pub elements: Vec<Element>,
    /// What the snapshot cost.
    pub stats: SnapshotStats,
}

impl Snapshot {
    /// Looks up an element by the number the planner used.
    #[must_use]
    pub fn element(&self, index: ElementIndex) -> Option<&Element> {
        self.elements.get(index.offset())
    }
}

#[cfg(test)]
mod tests {
    use alloc::borrow::ToOwned;

    use super::*;

    fn element(index: u32, role: Role, label: &str) -> Element {
        Element {
            index: ElementIndex::new(index).unwrap(),
            depth: 0,
            role,
            label: label.to_owned(),
            value: None,
            frame: None,
            enabled: true,
            focused: false,
        }
    }

    #[test]
    fn elements_are_found_by_their_one_based_number() {
        let snapshot = Snapshot {
            id: 1,
            taken_at: Nanos::ZERO,
            pid: 42,
            window_title: "Inbox".to_owned(),
            window_frame: None,
            elements: alloc::vec![
                element(1, Role::Button, "Compose"),
                element(2, Role::TextField, "Search"),
            ],
            stats: SnapshotStats::default(),
        };
        assert_eq!(
            snapshot
                .element(ElementIndex::new(2).unwrap())
                .unwrap()
                .label,
            "Search"
        );
        assert!(snapshot.element(ElementIndex::new(3).unwrap()).is_none());
    }

    #[test]
    fn actionable_roles_are_the_interactive_ones() {
        assert!(Role::Button.is_actionable());
        assert!(Role::TextField.is_actionable());
        assert!(!Role::StaticText.is_actionable());
        assert!(Role::TextArea.is_text_input());
        assert!(!Role::Button.is_text_input());
    }
}
