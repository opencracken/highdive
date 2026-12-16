//! Reading windows and acting on them through the accessibility API.
//!
//! This is Highdive's main way of seeing. A window read as structure costs a
//! fraction of the same window as pixels, and it names every control, so an
//! action can address "element 12" instead of a guessed coordinate.
//!
//! Almost all of the cost is round trips to the application being read, and
//! each one is answered on that application's main thread. Everything here
//! is shaped by that: one batched read per element instead of one per
//! attribute, whole subtrees skipped before they are read when they cannot
//! be on screen, and a hard budget so a huge window cannot stall a session.

use core::{ffi::c_void, ptr, time::Duration};

use core_foundation::{
    array::CFArray,
    base::{CFType, TCFType},
    boolean::CFBoolean,
    number::CFNumber,
    string::CFString,
};
use core_foundation_sys::{
    array::CFArrayRef,
    base::{CFIndex, CFRange, CFTypeRef},
    string::CFStringGetCharacters,
};
use highdive_core::platform::Clock;
use highdive_proto::{
    Element, ElementIndex, Nanos, Point, Rect, Role, Snapshot, SnapshotStats, Truncation,
};
use thiserror::Error;

use crate::{
    input::Gate,
    sys::{self, AXError, ax_error, ax_value},
};

/// Longest a single accessibility call may wait for the target application.
const MESSAGING_TIMEOUT_SECONDS: f32 = 0.25;

/// Longest value kept, in characters. A text area can hold a whole document.
const MAX_VALUE_CHARACTERS: usize = 200;

/// How far an element may have moved since the snapshot and still be the
/// one the plan meant, in points.
const FRAME_TOLERANCE: f64 = 1.0;

/// Most displays whose bounds are read to know where the screen is.
const MAX_DISPLAYS: usize = 16;

/// The part of the screen in which an element can be seen: what the window
/// and the scrolling containers around it leave visible. `None` means
/// nothing is known to hide any of it.
type Clip = Option<Rect>;

/// Whose window to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subject {
    /// The application that has keyboard focus.
    Frontmost,
    /// The application with this process identifier.
    Process(i32),
}

/// Limits on one snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotOptions {
    /// Most elements kept.
    pub max_elements: u32,
    /// Most nodes read, kept or not.
    pub max_nodes: u32,
    /// Longest the walk may take.
    pub budget: Duration,
    /// Ask Chrome and Electron applications to build the accessibility tree
    /// for their web content. They do not by default, and building it costs
    /// the target application memory and processor time for as long as it
    /// stays on.
    pub expose_web_content: bool,
}

impl Default for SnapshotOptions {
    fn default() -> Self {
        Self {
            max_elements: 400,
            max_nodes: 4_000,
            budget: Duration::from_millis(150),
            expose_web_content: false,
        }
    }
}

/// Why a window could not be read or an element acted on.
///
/// The messages are written for a planner: each says what to do next.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AxError {
    /// This process lacks the Accessibility permission.
    #[error(
        "accessibility permission is not granted; enable it in System Settings > Privacy & Security > Accessibility"
    )]
    NotTrusted,
    /// No application has keyboard focus.
    #[error("no application has keyboard focus")]
    NoFocusedApplication,
    /// The application has no window to read.
    #[error("the application has no window")]
    NoWindow,
    /// The application did not answer, or not in time.
    #[error("the application is not responding; wait a moment, then try again")]
    NotResponding,
    /// The kill switch advanced before the action: the user took over.
    #[error("cancelled because the user took over")]
    Cancelled,
    /// An action named an element before any snapshot was taken.
    #[error("no snapshot has been taken yet; take one before acting on an element")]
    NoSnapshot,
    /// The snapshot has no element with this number.
    #[error("there is no element #{} in the current snapshot", .0.get())]
    UnknownElement(ElementIndex),
    /// The element changed or went away after the snapshot was taken.
    #[error("element #{} changed since the snapshot; take a new snapshot", .0.get())]
    StaleElement(ElementIndex),
    /// No part of the element is where it can be seen.
    #[error("element #{} is not visible; scroll it into view first, then look again", .0.get())]
    NotVisible(ElementIndex),
    /// The element does not support the operation.
    #[error("element #{} does not support `{operation}`; click it instead", index.get())]
    Unsupported {
        /// The element.
        index: ElementIndex,
        /// What was attempted.
        operation: &'static str,
    },
    /// The accessibility API reported a failure.
    #[error("the accessibility call `{call}` failed with code {code}")]
    Api {
        /// The function that failed.
        call: &'static str,
        /// The `AXError` it returned.
        code: i32,
    },
}

/// The attribute and action names this module uses, created once.
struct Names {
    /// Everything read about a node in one round trip, in [`BATCH`] order.
    batch: CFArray<CFString>,
    value: CFString,
    focused: CFString,
    focused_application: CFString,
    focused_window: CFString,
    main_window: CFString,
    windows: CFString,
    title: CFString,
    press: CFString,
    manual_accessibility: CFString,
    enhanced_user_interface: CFString,
}

/// The attributes read for every node, in the order their values come back.
const BATCH: [&str; 12] = [
    "AXRole",
    "AXSubrole",
    "AXTitle",
    "AXDescription",
    "AXPlaceholderValue",
    "AXEnabled",
    "AXFocused",
    "AXPosition",
    "AXSize",
    "AXChildren",
    "AXVisibleChildren",
    "AXVisibleRows",
];

impl Names {
    fn new() -> Self {
        let batch: Vec<CFString> = BATCH
            .iter()
            .map(|name| CFString::from_static_string(name))
            .collect();
        Self {
            batch: CFArray::from_CFTypes(&batch),
            value: CFString::from_static_string("AXValue"),
            focused: CFString::from_static_string("AXFocused"),
            focused_application: CFString::from_static_string("AXFocusedApplication"),
            focused_window: CFString::from_static_string("AXFocusedWindow"),
            main_window: CFString::from_static_string("AXMainWindow"),
            windows: CFString::from_static_string("AXWindows"),
            title: CFString::from_static_string("AXTitle"),
            press: CFString::from_static_string("AXPress"),
            manual_accessibility: CFString::from_static_string("AXManualAccessibility"),
            enhanced_user_interface: CFString::from_static_string("AXEnhancedUserInterface"),
        }
    }
}

/// What one batched read says about a node.
#[derive(Default)]
struct Node {
    role: String,
    subrole: String,
    title: String,
    description: String,
    placeholder: String,
    enabled: bool,
    focused: bool,
    position: Option<Point>,
    size: Option<(f64, f64)>,
    children: Vec<CFType>,
    visible_children: Vec<CFType>,
    visible_rows: Vec<CFType>,
}

impl Node {
    fn frame(&self) -> Option<Rect> {
        let (position, (width, height)) = (self.position?, self.size?);
        Some(Rect {
            x: position.x,
            y: position.y,
            width,
            height,
        })
    }

    /// The children worth walking: only the visible ones when the element
    /// can say which those are, so a table of ten thousand rows costs what
    /// its dozen visible rows cost.
    fn into_children(self) -> Vec<CFType> {
        let lists_rows = matches!(self.role.as_str(), "AXTable" | "AXOutline");
        if lists_rows && !self.visible_rows.is_empty() {
            self.visible_rows
        } else if !self.visible_children.is_empty() {
            self.visible_children
        } else {
            self.children
        }
    }
}

/// A snapshot together with what is needed to act on its elements.
struct Taken {
    snapshot: Snapshot,
    /// The accessibility object behind each element, in the same order.
    handles: Vec<CFType>,
    /// The accessibility role of each element, for checking it is unchanged.
    roles: Vec<String>,
    /// Where each element could be seen when it was read.
    clips: Vec<Clip>,
}

/// Reads windows and acts on their elements.
///
/// It holds accessibility objects, so it stays on the thread that created it.
pub struct Accessibility {
    names: Names,
    system_wide: CFType,
    taken: Option<Taken>,
    next_id: u64,
}

impl core::fmt::Debug for Accessibility {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Accessibility")
            .field(
                "snapshot",
                &self.taken.as_ref().map(|taken| taken.snapshot.id),
            )
            .finish_non_exhaustive()
    }
}

impl Default for Accessibility {
    fn default() -> Self {
        Self::new()
    }
}

impl Accessibility {
    /// Prepares to read windows. Reads nothing yet and needs no permission.
    #[must_use]
    pub fn new() -> Self {
        // SAFETY: the function returns a new object that this call owns.
        let system_wide =
            unsafe { CFType::wrap_under_create_rule(sys::AXUIElementCreateSystemWide()) };
        // Setting the timeout on the system-wide object applies it to every
        // accessibility call this process makes. A failure only means calls
        // keep the default timeout, so the result is not needed.
        // SAFETY: `system_wide` is a live accessibility object.
        let _: AXError = unsafe {
            sys::AXUIElementSetMessagingTimeout(
                system_wide.as_CFTypeRef(),
                MESSAGING_TIMEOUT_SECONDS,
            )
        };
        Self {
            names: Names::new(),
            system_wide,
            taken: None,
            next_id: 1,
        }
    }

    /// The latest snapshot, if one has been taken.
    #[must_use]
    pub fn current(&self) -> Option<&Snapshot> {
        self.taken.as_ref().map(|taken| &taken.snapshot)
    }

    /// Reads the focused window of `subject`.
    ///
    /// A snapshot that hit a limit in `options`, or that has parts that
    /// could not be read, is still returned, with [`SnapshotStats::truncated`]
    /// saying why and [`SnapshotStats::unreadable`] how many parts are missing.
    ///
    /// The previous snapshot is forgotten first, so after a failed reading
    /// no element number refers to anything.
    ///
    /// # Errors
    ///
    /// Returns [`AxError::NotTrusted`] without the Accessibility permission,
    /// [`AxError::NoFocusedApplication`] or [`AxError::NoWindow`] when there
    /// is nothing to read, and [`AxError::NotResponding`] when the
    /// application does not answer in time or its window cannot be read.
    pub fn snapshot(
        &mut self,
        subject: Subject,
        options: &SnapshotOptions,
        clock: &dyn Clock,
    ) -> Result<&Snapshot, AxError> {
        self.taken = None;
        if sys::AXIsProcessTrusted() == 0 {
            return Err(AxError::NotTrusted);
        }
        let started = clock.now();
        let deadline = started.after(options.budget);
        let application = self.application(subject)?;
        let pid = pid_of(&application)?;
        if options.expose_web_content {
            in_time(clock, deadline)?;
            self.expose_web_content(&application);
        }
        let window = self.window(&application, clock, deadline)?;
        in_time(clock, deadline)?;
        let title = copy_attribute(&window, &self.names.title);
        in_time(clock, deadline)?;

        let mut walk = Walk {
            names: &self.names,
            options,
            clock,
            deadline,
            screen: screen(),
            window_frame: None,
            elements: Vec::new(),
            handles: Vec::new(),
            roles: Vec::new(),
            clips: Vec::new(),
            stats: SnapshotStats::default(),
        };
        let window_title = if let Ok(title) = title {
            title.as_ref().and_then(string).unwrap_or_default()
        } else {
            walk.unreadable();
            String::new()
        };
        walk.run(window)?;
        let Walk {
            window_frame,
            elements,
            handles,
            roles,
            clips,
            mut stats,
            ..
        } = walk;
        let finished = clock.now();
        stats.elapsed_micros =
            u64::try_from(finished.since(started).as_micros()).unwrap_or(u64::MAX);

        let snapshot = Snapshot {
            id: self.next_id,
            taken_at: finished,
            pid,
            window_title,
            window_frame,
            elements,
            stats,
        };
        self.next_id = self.next_id.saturating_add(1);
        Ok(&self
            .taken
            .insert(Taken {
                snapshot,
                handles,
                roles,
                clips,
            })
            .snapshot)
    }

    /// Activates an element, as a click on it would.
    ///
    /// An application that is busy with what the press started, such as a
    /// menu or a dialog it opened, may answer only after the timeout. That
    /// counts as done: the header says the action may well have happened,
    /// and pressing again could undo it or do it twice.
    ///
    /// # Errors
    ///
    /// Returns [`AxError::Cancelled`] if the gate closed before the press,
    /// and another error if the element is unknown, has changed since the
    /// snapshot, or cannot be pressed.
    pub fn press(&self, gate: &Gate<'_>, index: ElementIndex) -> Result<(), AxError> {
        act_after_check(
            gate,
            || self.validated(index).map(|(handle, _)| handle),
            |handle| {
                // SAFETY: `handle` is a live accessibility object and the
                // action name is a live string.
                unsafe {
                    sys::AXUIElementPerformAction(
                        handle.as_CFTypeRef(),
                        self.names.press.as_concrete_TypeRef(),
                    )
                }
            },
            |code| acted(code, index, "press", "AXUIElementPerformAction"),
        )
    }

    /// Gives an element keyboard focus.
    ///
    /// # Errors
    ///
    /// Returns [`AxError::Cancelled`] if the gate closed first, and another
    /// error if the element is unknown, has changed since the snapshot, or
    /// cannot take focus.
    pub fn focus(&self, gate: &Gate<'_>, index: ElementIndex) -> Result<(), AxError> {
        act_after_check(
            gate,
            || self.validated(index).map(|(handle, _)| handle),
            |handle| {
                set_attribute(
                    handle,
                    &self.names.focused,
                    &CFBoolean::true_value().as_CFType(),
                )
            },
            |code| acted(code, index, "focus", "AXUIElementSetAttributeValue"),
        )
    }

    /// Replaces the text of a field.
    ///
    /// # Errors
    ///
    /// Returns [`AxError::Cancelled`] if the gate closed first, and another
    /// error if the element is unknown, has changed since the snapshot, or
    /// does not hold settable text.
    pub fn set_value(
        &self,
        gate: &Gate<'_>,
        index: ElementIndex,
        text: &str,
    ) -> Result<(), AxError> {
        act_after_check(
            gate,
            || self.validated(index).map(|(handle, _)| handle),
            |handle| set_attribute(handle, &self.names.value, &CFString::new(text).as_CFType()),
            |code| acted(code, index, "set", "AXUIElementSetAttributeValue"),
        )
    }

    /// Where a pointer aimed at an element should go: the centre of the
    /// part of it that can be seen now.
    ///
    /// The element is first checked to be the one the snapshot described,
    /// as before a press.
    ///
    /// # Errors
    ///
    /// Returns an error if the element is unknown, has changed since the
    /// snapshot, reports no position, or cannot be seen at all.
    pub fn aim(&self, index: ElementIndex) -> Result<Point, AxError> {
        let (_, frame) = self.validated(index)?;
        let taken = self.taken.as_ref().ok_or(AxError::NoSnapshot)?;
        let clip = taken
            .clips
            .get(index.offset())
            .copied()
            .ok_or(AxError::UnknownElement(index))?;
        let frame = frame.ok_or(AxError::Unsupported {
            index,
            operation: "locate",
        })?;
        visible_centre(frame, clip).ok_or(AxError::NotVisible(index))
    }

    /// The element's handle and its frame now, after checking that it is
    /// still the element the snapshot described: same role, same place,
    /// same name.
    fn validated(&self, index: ElementIndex) -> Result<(&CFType, Option<Rect>), AxError> {
        let taken = self.taken.as_ref().ok_or(AxError::NoSnapshot)?;
        let unknown = AxError::UnknownElement(index);
        let handle = taken
            .handles
            .get(index.offset())
            .ok_or_else(|| unknown.clone())?;
        let role = taken
            .roles
            .get(index.offset())
            .ok_or_else(|| unknown.clone())?;
        let element = taken.snapshot.element(index).ok_or(unknown)?;

        let live = read_node(handle, &self.names).map_err(|code| {
            failure(
                code,
                index,
                "read",
                "AXUIElementCopyMultipleAttributeValues",
            )
        })?;
        let now = Seen {
            role: &live.role,
            frame: live.frame(),
            label: &self.label_of(handle, &live),
        };
        if changed(element, role, &now) {
            return Err(AxError::StaleElement(index));
        }
        Ok((handle, now.frame))
    }

    /// The name the walk would give a node, read from it now.
    fn label_of(&self, handle: &CFType, node: &Node) -> String {
        let role = classify(&node.role, &node.subrole);
        // Unnamed static text is named by what it says, which takes one
        // more round trip to read.
        let value = (role == Role::StaticText && reads_value(role, node))
            .then(|| copy_attribute(handle, &self.names.value).ok().flatten())
            .flatten()
            .and_then(|value| display(&value));
        label_and_value(role, node, value).0
    }

    fn application(&self, subject: Subject) -> Result<CFType, AxError> {
        match subject {
            Subject::Process(pid) => {
                // SAFETY: the function returns a new object that this call owns.
                Ok(unsafe {
                    CFType::wrap_under_create_rule(sys::AXUIElementCreateApplication(pid))
                })
            }
            Subject::Frontmost => {
                copy_attribute(&self.system_wide, &self.names.focused_application)
                    .map_err(read_error)?
                    .filter(is_element)
                    .ok_or(AxError::NoFocusedApplication)
            }
        }
    }

    /// The application's focused window, or else its main one, or else the
    /// first it lists.
    ///
    /// An application that does not answer is not one without a window, so
    /// when none is found the first real failure is reported instead. One
    /// that will only repeat, such as a timeout, ends the search at once:
    /// asking again would only wait again.
    fn window(
        &self,
        application: &CFType,
        clock: &dyn Clock,
        deadline: Nanos,
    ) -> Result<CFType, AxError> {
        let mut first_failure = None;
        for name in [
            &self.names.focused_window,
            &self.names.main_window,
            &self.names.windows,
        ] {
            in_time(clock, deadline)?;
            match copy_attribute(application, name) {
                Ok(value) => {
                    if let Some(window) = value.and_then(window_in) {
                        return Ok(window);
                    }
                }
                Err(code) if ends_search(code) => return Err(read_error(code)),
                Err(code) => {
                    first_failure.get_or_insert(code);
                }
            }
        }
        Err(first_failure.map_or(AxError::NoWindow, read_error))
    }

    /// Asks a Chromium-based application to build its accessibility tree.
    fn expose_web_content(&self, application: &CFType) {
        let on = CFBoolean::true_value().as_CFType();
        let code = set_attribute(application, &self.names.manual_accessibility, &on);
        if code == ax_error::ATTRIBUTE_UNSUPPORTED {
            // Older Chromium only understands the attribute meant for screen
            // readers. If that is refused too there is nothing more to try.
            let _: AXError = set_attribute(application, &self.names.enhanced_user_interface, &on);
        }
    }
}

/// One walk over a window.
struct Walk<'a> {
    names: &'a Names,
    options: &'a SnapshotOptions,
    clock: &'a dyn Clock,
    deadline: Nanos,
    /// The bounds of all the displays, which is where a menu, popover or
    /// sheet can be seen, whatever window it belongs to.
    screen: Clip,
    window_frame: Option<Rect>,
    elements: Vec<Element>,
    handles: Vec<CFType>,
    roles: Vec<String>,
    clips: Vec<Clip>,
    stats: SnapshotStats,
}

impl Walk<'_> {
    /// Visits `window` and everything in it, depth first in reading order.
    ///
    /// # Errors
    ///
    /// Fails when the window itself cannot be read, or the permission has
    /// gone. A part inside it that cannot be read is counted and skipped.
    fn run(&mut self, window: CFType) -> Result<(), AxError> {
        // Each entry is a node, the number of kept elements above it, and
        // where its parent leaves it room to be seen.
        let mut stack: Vec<(CFType, u16, Clip)> = vec![(window, 0, None)];
        let mut is_window = true;
        while let Some((handle, depth, inherited)) = stack.pop() {
            // The window is always read: without it there is no snapshot.
            if !is_window && let Some(limit) = self.limit_reached() {
                self.stats.truncated = Some(limit);
                break;
            }
            self.stats.nodes_visited = self.stats.nodes_visited.saturating_add(1);
            self.stats.round_trips = self.stats.round_trips.saturating_add(1);
            let node = match read_node(&handle, self.names) {
                Ok(node) => node,
                Err(code) if is_window || code == ax_error::API_DISABLED => {
                    return Err(window_unreadable(code));
                }
                Err(_) => {
                    self.unreadable();
                    continue;
                }
            };

            let frame = node.frame();
            let clip = own_clip(&node.role, inherited, self.screen);
            let inner = if is_window {
                self.window_frame = frame;
                frame
            } else if hidden(frame, clip) {
                continue;
            } else {
                child_clip(&node.role, frame, clip)
            };
            is_window = false;

            let role = classify(&node.role, &node.subrole);
            let value = if reads_value(role, &node) {
                if let Some(limit) = self.limit_reached() {
                    self.stats.truncated = Some(limit);
                    break;
                }
                self.value_of(&handle)
            } else {
                None
            };
            let (label, value) = label_and_value(role, &node, value);
            let kept = role.is_actionable() || !label.is_empty() || value.is_some();
            let below = if kept { depth.saturating_add(1) } else { depth };

            if kept && let Some(index) = self.next_index() {
                self.elements.push(Element {
                    index,
                    depth,
                    role,
                    label,
                    value,
                    frame,
                    enabled: node.enabled,
                    focused: node.focused,
                });
                self.handles.push(handle);
                self.roles.push(node.role.clone());
                self.clips.push(clip);
            }
            if descends(role) {
                // Reversed, so the first child is popped first.
                stack.extend(
                    node.into_children()
                        .into_iter()
                        .rev()
                        .map(|child| (child, below, inner)),
                );
            }
        }
        if self.stats.truncated.is_none() && self.stats.unreadable > 0 {
            self.stats.truncated = Some(Truncation::Unreadable);
        }
        Ok(())
    }

    /// Counts a part of the window that could not be read.
    fn unreadable(&mut self) {
        self.stats.unreadable = self.stats.unreadable.saturating_add(1);
    }

    fn limit_reached(&self) -> Option<Truncation> {
        let kept = u32::try_from(self.elements.len()).unwrap_or(u32::MAX);
        if kept >= self.options.max_elements {
            Some(Truncation::ElementLimit)
        } else if self.stats.nodes_visited >= self.options.max_nodes
            || self.clock.now() >= self.deadline
        {
            Some(Truncation::TimeBudget)
        } else {
            None
        }
    }

    fn next_index(&self) -> Option<ElementIndex> {
        let next = u32::try_from(self.elements.len()).ok()?.checked_add(1)?;
        ElementIndex::new(next)
    }

    fn value_of(&mut self, handle: &CFType) -> Option<String> {
        self.stats.round_trips = self.stats.round_trips.saturating_add(1);
        if let Ok(value) = copy_attribute(handle, &self.names.value) {
            display(&value?)
        } else {
            self.unreadable();
            None
        }
    }
}

/// Fails with [`AxError::NotResponding`] once the reading's time is up.
fn in_time(clock: &dyn Clock, deadline: Nanos) -> Result<(), AxError> {
    if clock.now() >= deadline {
        Err(AxError::NotResponding)
    } else {
        Ok(())
    }
}

/// The error for a window whose own read failed with `code`.
fn window_unreadable(code: AXError) -> AxError {
    if code == ax_error::API_DISABLED {
        AxError::NotTrusted
    } else {
        AxError::NotResponding
    }
}

/// The error for a failed read of an application or its windows.
fn read_error(code: AXError) -> AxError {
    match code {
        ax_error::API_DISABLED => AxError::NotTrusted,
        ax_error::CANNOT_COMPLETE => AxError::NotResponding,
        other => AxError::Api {
            call: "AXUIElementCopyAttributeValue",
            code: other,
        },
    }
}

/// Whether a failure to read one of an application's windows would only
/// repeat for the next.
const fn ends_search(code: AXError) -> bool {
    matches!(code, ax_error::API_DISABLED | ax_error::CANNOT_COMPLETE)
}

/// The window an attribute names: the value itself, or the first of a list.
fn window_in(value: CFType) -> Option<CFType> {
    if is_element(&value) {
        Some(value)
    } else {
        elements_in(value.as_CFTypeRef()).into_iter().next()
    }
}

/// The containers whose frame hides what is scrolled out of it.
fn clips_children(role: &str) -> bool {
    matches!(
        role,
        "AXScrollArea" | "AXWebArea" | "AXTable" | "AXOutline" | "AXList"
    )
}

/// The containers that may legitimately extend past their window.
fn escapes_window(role: &str) -> bool {
    matches!(role, "AXMenu" | "AXPopover" | "AXSheet")
}

/// Where a node with this accessibility role can be seen, given where its
/// parent left it room: anywhere on the screen for a menu, popover or sheet.
fn own_clip(role: &str, inherited: Clip, screen: Clip) -> Clip {
    if escapes_window(role) {
        screen
    } else {
        inherited
    }
}

/// Where the children of a node can be seen: inside its frame too, when it
/// is a container that scrolls.
fn child_clip(role: &str, frame: Option<Rect>, clip: Clip) -> Clip {
    match frame {
        Some(frame) if clips_children(role) => Some(match clip {
            Some(clip) => intersection(clip, frame).unwrap_or(NOWHERE),
            None => frame,
        }),
        Some(_) | None => clip,
    }
}

/// A clip that leaves nothing visible.
const NOWHERE: Rect = Rect {
    x: 0.0,
    y: 0.0,
    width: 0.0,
    height: 0.0,
};

/// The rectangle two rectangles share, if they share any area.
fn intersection(a: Rect, b: Rect) -> Option<Rect> {
    let left = a.x.max(b.x);
    let top = a.y.max(b.y);
    let right = (a.x + a.width).min(b.x + b.width);
    let bottom = (a.y + a.height).min(b.y + b.height);
    let shared = Rect {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    };
    (!shared.is_empty()).then_some(shared)
}

/// The smallest rectangle around all of `rects`.
fn bounding(rects: impl IntoIterator<Item = Rect>) -> Option<Rect> {
    rects
        .into_iter()
        .filter(|rect| !rect.is_empty())
        .reduce(|a, b| {
            let left = a.x.min(b.x);
            let top = a.y.min(b.y);
            Rect {
                x: left,
                y: top,
                width: (a.x + a.width).max(b.x + b.width) - left,
                height: (a.y + a.height).max(b.y + b.height) - top,
            }
        })
}

/// Where a pointer aimed at an element with `frame` goes: the centre of the
/// part of it inside `clip`, or nowhere if none of it is.
fn visible_centre(frame: Rect, clip: Clip) -> Option<Point> {
    let visible = match clip {
        Some(clip) => intersection(frame, clip)?,
        None => frame,
    };
    (!visible.is_empty()).then(|| visible.center())
}

/// The bounds of every active display together, in the same global
/// coordinates as accessibility frames.
fn screen() -> Clip {
    let mut displays = [0; MAX_DISPLAYS];
    let mut count = 0;
    // SAFETY: `displays` has room for the `MAX_DISPLAYS` identifiers the call
    // is allowed to store, and `count` is a valid place for the result.
    let status = unsafe {
        sys::CGGetActiveDisplayList(
            u32::try_from(MAX_DISPLAYS).unwrap_or(0),
            displays.as_mut_ptr(),
            &raw mut count,
        )
    };
    if status != sys::CG_ERROR_SUCCESS {
        return None;
    }
    let listed = usize::try_from(count).unwrap_or(0);
    bounding(displays.into_iter().take(listed).map(|display| {
        let bounds = sys::CGDisplayBounds(display);
        Rect {
            x: bounds.origin.x,
            y: bounds.origin.y,
            width: bounds.size.width,
            height: bounds.size.height,
        }
    }))
}

/// An element as read now, for comparing with the snapshot.
struct Seen<'a> {
    role: &'a str,
    frame: Option<Rect>,
    label: &'a str,
}

/// Whether an element is no longer the one the snapshot described: another
/// kind of control, somewhere else, or under another name. The name is what
/// the safety rules judged, so a button that went from "Continue" to
/// "Erase" in place is not the button that was approved.
fn changed(before: &Element, role_before: &str, now: &Seen<'_>) -> bool {
    let moved = match (before.frame, now.frame) {
        (Some(before), Some(now)) => !same_place(before, now),
        (Some(_), None) | (None, Some(_)) => true,
        (None, None) => false,
    };
    now.role != role_before || moved || now.label != before.label
}

/// Maps an accessibility role and subrole to the kind of control it is.
fn classify(role: &str, subrole: &str) -> Role {
    match (role, subrole) {
        ("AXTextField", "AXSecureTextField") => Role::SecureTextField,
        ("AXRadioButton", "AXTabButton") => Role::Tab,
        ("AXButton", _) => Role::Button,
        ("AXLink", _) => Role::Link,
        ("AXTextField", _) => Role::TextField,
        ("AXTextArea", _) => Role::TextArea,
        ("AXCheckBox", _) => Role::CheckBox,
        ("AXRadioButton", _) => Role::RadioButton,
        ("AXPopUpButton", _) => Role::PopUpButton,
        ("AXComboBox", _) => Role::ComboBox,
        ("AXMenuButton", _) => Role::MenuButton,
        ("AXMenuItem" | "AXMenuBarItem", _) => Role::MenuItem,
        ("AXSlider", _) => Role::Slider,
        ("AXDisclosureTriangle", _) => Role::Disclosure,
        ("AXStaticText", _) => Role::StaticText,
        ("AXHeading", _) => Role::Heading,
        ("AXImage", _) => Role::Image,
        ("AXRow", _) => Role::Row,
        ("AXCell", _) => Role::Cell,
        (
            "AXGroup" | "AXScrollArea" | "AXSplitGroup" | "AXTabGroup" | "AXToolbar" | "AXList"
            | "AXOutline" | "AXTable" | "AXWebArea" | "AXWindow" | "AXLayoutArea" | "AXBrowser",
            _,
        ) => Role::Group,
        _ => Role::Other,
    }
}

/// Whether the element's value is worth a second round trip.
///
/// The value of a password field is never requested: its contents must not
/// enter this process at all.
fn reads_value(role: Role, node: &Node) -> bool {
    match role {
        Role::TextField
        | Role::TextArea
        | Role::ComboBox
        | Role::CheckBox
        | Role::RadioButton
        | Role::Slider
        | Role::PopUpButton => true,
        Role::StaticText => node.title.is_empty() && node.description.is_empty(),
        Role::SecureTextField
        | Role::Button
        | Role::Link
        | Role::MenuButton
        | Role::MenuItem
        | Role::Tab
        | Role::Disclosure
        | Role::Heading
        | Role::Image
        | Role::Row
        | Role::Cell
        | Role::Group
        | Role::Other => false,
    }
}

/// Whether the walk goes into the element's children.
///
/// The children of a text field are ranges of its own text, which say
/// nothing the value did not.
const fn descends(role: Role) -> bool {
    !role.is_text_input()
}

/// Chooses the element's label, and what remains as its value.
///
/// The label is the first name the application offers. Static text has no
/// name of its own, so what it says becomes its label.
fn label_and_value(role: Role, node: &Node, value: Option<String>) -> (String, Option<String>) {
    let named = [&node.title, &node.description, &node.placeholder]
        .into_iter()
        .map(|name| name.trim())
        .find(|name| !name.is_empty());
    match (named, value) {
        (Some(name), value) => (name.to_owned(), value),
        (None, Some(text)) if role == Role::StaticText => (text, None),
        (None, value) => (String::new(), value),
    }
}

/// Whether an element cannot be seen: it has no area, or lies wholly
/// outside where its containers leave it room.
///
/// An element that reports no frame is kept: it may still have children that do.
fn hidden(frame: Option<Rect>, clip: Clip) -> bool {
    match (frame, clip) {
        (Some(frame), Some(clip)) => frame.is_empty() || !frame.intersects(clip),
        (Some(frame), None) => frame.is_empty(),
        (None, _) => false,
    }
}

fn same_place(before: Rect, now: Rect) -> bool {
    [
        before.x - now.x,
        before.y - now.y,
        before.width - now.width,
        before.height - now.height,
    ]
    .into_iter()
    .all(|difference| difference.abs() <= FRAME_TOLERANCE)
}

/// Turns a failed call on an element into the error a planner can act on.
fn failure(
    code: AXError,
    index: ElementIndex,
    operation: &'static str,
    call: &'static str,
) -> AxError {
    match code {
        ax_error::API_DISABLED => AxError::NotTrusted,
        ax_error::INVALID_ELEMENT => AxError::StaleElement(index),
        ax_error::CANNOT_COMPLETE => AxError::NotResponding,
        ax_error::ATTRIBUTE_UNSUPPORTED | ax_error::ACTION_UNSUPPORTED => {
            AxError::Unsupported { index, operation }
        }
        _ => AxError::Api { call, code },
    }
}

/// What the code returned by a call that acts on an element means.
///
/// `kAXErrorCannotComplete` from such a call means the application did not
/// answer within the timeout, which is what happens when the action opens a
/// menu or a dialog: `AXUIElement.h` says it "does not necessarily mean that
/// the function has failed". The action was delivered, so it is reported as
/// done and never tried again. The timeout stays short, because a longer one
/// would hold the hands for as long as the menu stays open.
fn acted(
    code: AXError,
    index: ElementIndex,
    operation: &'static str,
    call: &'static str,
) -> Result<(), AxError> {
    match code {
        ax_error::SUCCESS | ax_error::CANNOT_COMPLETE => Ok(()),
        other => Err(failure(other, index, operation, call)),
    }
}

/// Acts on an element only if the gate is still open once `check` has read
/// it back from its application.
///
/// That read is a round trip which can take as long as the messaging
/// timeout, and the user may take over while it is under way, so the gate
/// is consulted after it, immediately before `act`.
fn act_after_check<T>(
    gate: &Gate<'_>,
    check: impl FnOnce() -> Result<T, AxError>,
    act: impl FnOnce(T) -> AXError,
    outcome: impl FnOnce(AXError) -> Result<(), AxError>,
) -> Result<(), AxError> {
    let checked = check()?;
    if !gate.permits() {
        return Err(AxError::Cancelled);
    }
    outcome(act(checked))
}

/// Reads everything [`BATCH`] names about one element, in one round trip.
fn read_node(handle: &CFType, names: &Names) -> Result<Node, AXError> {
    let mut values: CFArrayRef = ptr::null();
    // SAFETY: `handle` is a live accessibility object, the attribute array is
    // a live array of strings, and `values` is a valid place for the result.
    let code = unsafe {
        sys::AXUIElementCopyMultipleAttributeValues(
            handle.as_CFTypeRef(),
            names.batch.as_concrete_TypeRef(),
            0,
            &raw mut values,
        )
    };
    if code != ax_error::SUCCESS || values.is_null() {
        return Err(code);
    }
    // SAFETY: the call succeeded, so `values` is an array this call owns.
    let values = unsafe { CFArray::<*const c_void>::wrap_under_create_rule(values) };
    let mut slots = values.get_all_values().into_iter().map(present);
    let mut next = || slots.next().flatten();

    Ok(Node {
        role: next().and_then(|value| string(&value)).unwrap_or_default(),
        subrole: next().and_then(|value| string(&value)).unwrap_or_default(),
        title: next().and_then(|value| string(&value)).unwrap_or_default(),
        description: next().and_then(|value| string(&value)).unwrap_or_default(),
        placeholder: next().and_then(|value| string(&value)).unwrap_or_default(),
        // A control that does not say whether it is enabled is usable.
        enabled: next().and_then(|value| boolean(&value)).unwrap_or(true),
        focused: next().and_then(|value| boolean(&value)).unwrap_or(false),
        position: next().and_then(|value| point(&value)),
        size: next().and_then(|value| size(&value)),
        children: next()
            .map(|value| elements_in(value.as_CFTypeRef()))
            .unwrap_or_default(),
        visible_children: next()
            .map(|value| elements_in(value.as_CFTypeRef()))
            .unwrap_or_default(),
        visible_rows: next()
            .map(|value| elements_in(value.as_CFTypeRef()))
            .unwrap_or_default(),
    })
}

/// A value from a batched read, or `None` where the element had no such attribute.
///
/// Missing attributes come back as an error wrapped in an `AXValue`, not as null.
fn present(value: *const c_void) -> Option<CFType> {
    if value.is_null() {
        return None;
    }
    // SAFETY: `value` is a non-null item of a live array, which keeps it
    // alive; wrapping under the get rule takes a reference of our own.
    let value = unsafe { CFType::wrap_under_get_rule(value) };
    (ax_value_type(&value) != Some(ax_value::ERROR)).then_some(value)
}

/// Reads one attribute. `Ok(None)` means the element has no such attribute.
fn copy_attribute(handle: &CFType, name: &CFString) -> Result<Option<CFType>, AXError> {
    let mut value: CFTypeRef = ptr::null();
    // SAFETY: `handle` is a live accessibility object, `name` a live string,
    // and `value` a valid place for the result.
    let code = unsafe {
        sys::AXUIElementCopyAttributeValue(
            handle.as_CFTypeRef(),
            name.as_concrete_TypeRef(),
            &raw mut value,
        )
    };
    match code {
        ax_error::SUCCESS if !value.is_null() => {
            // SAFETY: the call succeeded, so `value` is an object this call owns.
            Ok(Some(unsafe { CFType::wrap_under_create_rule(value) }))
        }
        ax_error::SUCCESS | ax_error::NO_VALUE | ax_error::ATTRIBUTE_UNSUPPORTED => Ok(None),
        other => Err(other),
    }
}

fn set_attribute(handle: &CFType, name: &CFString, value: &CFType) -> AXError {
    // SAFETY: all three are live Core Foundation objects for the duration of the call.
    unsafe {
        sys::AXUIElementSetAttributeValue(
            handle.as_CFTypeRef(),
            name.as_concrete_TypeRef(),
            value.as_CFTypeRef(),
        )
    }
}

fn pid_of(application: &CFType) -> Result<i32, AxError> {
    let mut pid = 0;
    // SAFETY: `application` is a live accessibility object and `pid` is a
    // valid place for the result.
    let code = unsafe { sys::AXUIElementGetPid(application.as_CFTypeRef(), &raw mut pid) };
    match code {
        ax_error::SUCCESS => Ok(pid),
        ax_error::API_DISABLED => Err(AxError::NotTrusted),
        other => Err(AxError::Api {
            call: "AXUIElementGetPid",
            code: other,
        }),
    }
}

fn is_element(value: &CFType) -> bool {
    value.type_of() == sys::AXUIElementGetTypeID()
}

/// The accessibility objects in an array value, in order. Empty for anything else.
fn elements_in(value: CFTypeRef) -> Vec<CFType> {
    if value.is_null() {
        return Vec::new();
    }
    // SAFETY: `value` is a live object; wrapping under the get rule takes a
    // reference of our own.
    let value = unsafe { CFType::wrap_under_get_rule(value) };
    let Some(array) = value.downcast::<CFArray>() else {
        return Vec::new();
    };
    array
        .get_all_values()
        .into_iter()
        .filter_map(present)
        .filter(is_element)
        .collect()
}

fn string(value: &CFType) -> Option<String> {
    value
        .downcast::<CFString>()
        .map(|text| text_of(&text, usize::MAX))
}

/// The text of a string another application gave us, or of its first
/// `most_units` UTF-16 units.
///
/// Such a string can hold anything, including half of a surrogate pair (a
/// web page can put one in its title). `CFString`'s own conversion asserts
/// on that, so the units are copied as they are and converted here, with
/// any that do not form a character replaced by U+FFFD.
fn text_of(string: &CFString, most_units: usize) -> String {
    let length = usize::try_from(string.char_len())
        .unwrap_or(0)
        .min(most_units);
    let mut units = vec![0_u16; length];
    let range = CFRange {
        location: 0,
        length: CFIndex::try_from(length).unwrap_or(0),
    };
    // SAFETY: `string` is a live string, `range` lies within it because its
    // length is at most the string's, and `units` has room for exactly
    // `range.length` units.
    unsafe { CFStringGetCharacters(string.as_concrete_TypeRef(), range, units.as_mut_ptr()) };
    String::from_utf16_lossy(&units)
}

fn boolean(value: &CFType) -> Option<bool> {
    value.downcast::<CFBoolean>().map(bool::from)
}

/// The `AXValueType` of a value, if it is an `AXValue` at all.
fn ax_value_type(value: &CFType) -> Option<u32> {
    if value.type_of() != sys::AXValueGetTypeID() {
        return None;
    }
    // SAFETY: the type check above established that this is an `AXValue`.
    Some(unsafe { sys::AXValueGetType(value.as_CFTypeRef()) })
}

fn point(value: &CFType) -> Option<Point> {
    if ax_value_type(value) != Some(ax_value::POINT) {
        return None;
    }
    let mut point = sys::CGPoint::default();
    // SAFETY: the value holds a `CGPoint`, as just checked, and `point` is a
    // `CGPoint` to copy it into.
    let copied = unsafe {
        sys::AXValueGetValue(
            value.as_CFTypeRef(),
            ax_value::POINT,
            (&raw mut point).cast(),
        )
    };
    (copied != 0).then_some(Point {
        x: point.x,
        y: point.y,
    })
}

fn size(value: &CFType) -> Option<(f64, f64)> {
    if ax_value_type(value) != Some(ax_value::SIZE) {
        return None;
    }
    let mut size = sys::CGSize::default();
    // SAFETY: the value holds a `CGSize`, as just checked, and `size` is a
    // `CGSize` to copy it into.
    let copied = unsafe {
        sys::AXValueGetValue(value.as_CFTypeRef(), ax_value::SIZE, (&raw mut size).cast())
    };
    (copied != 0).then_some((size.width, size.height))
}

/// An element's value as short text: what a field holds, whether a box is
/// ticked, where a slider stands.
fn display(value: &CFType) -> Option<String> {
    let text = if let Some(text) = value.downcast::<CFString>() {
        // Two units per character is the most a character can take, so this
        // is always enough for the characters kept below.
        text_of(&text, MAX_VALUE_CHARACTERS.saturating_mul(2))
    } else if let Some(flag) = value.downcast::<CFBoolean>() {
        if bool::from(flag) { "on" } else { "off" }.to_owned()
    } else if let Some(number) = value.downcast::<CFNumber>() {
        number
            .to_i64()
            .map(|whole| whole.to_string())
            .or_else(|| number.to_f64().map(|real| real.to_string()))?
    } else {
        return None;
    };
    let clipped: String = text.chars().take(MAX_VALUE_CHARACTERS).collect();
    Some(clipped)
}

#[cfg(test)]
mod tests {
    use core::cell::Cell;

    use highdive_core::{kill::KillSwitch, platform::ManualClock};

    use super::*;

    fn node(role: &str) -> Node {
        Node {
            role: role.to_owned(),
            enabled: true,
            ..Node::default()
        }
    }

    const fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn roles_map_to_the_kind_of_control() {
        let cases = [
            ("AXButton", "", Role::Button),
            ("AXTextField", "", Role::TextField),
            ("AXTextField", "AXSearchField", Role::TextField),
            ("AXTextField", "AXSecureTextField", Role::SecureTextField),
            ("AXRadioButton", "", Role::RadioButton),
            ("AXRadioButton", "AXTabButton", Role::Tab),
            ("AXMenuBarItem", "", Role::MenuItem),
            ("AXStaticText", "", Role::StaticText),
            ("AXWebArea", "", Role::Group),
            ("AXSomethingNew", "", Role::Other),
        ];
        for (role, subrole, expected) in cases {
            assert_eq!(classify(role, subrole), expected, "{role} {subrole}");
        }
    }

    #[test]
    fn a_password_fields_value_is_never_requested() {
        let field = node("AXTextField");
        assert!(reads_value(Role::TextField, &field));
        assert!(!reads_value(Role::SecureTextField, &field));
        assert!(!reads_value(Role::Button, &field));
    }

    #[test]
    fn static_text_is_read_only_when_it_has_no_name() {
        let mut text = node("AXStaticText");
        assert!(reads_value(Role::StaticText, &text));
        text.title = "Total".to_owned();
        assert!(!reads_value(Role::StaticText, &text));
    }

    #[test]
    fn the_label_is_the_first_name_offered() {
        let mut field = node("AXTextField");
        field.description = "  Search  ".to_owned();
        field.placeholder = "Type to search".to_owned();
        assert_eq!(
            label_and_value(Role::TextField, &field, Some("invoices".to_owned())),
            ("Search".to_owned(), Some("invoices".to_owned()))
        );
        field.title = "Find".to_owned();
        assert_eq!(label_and_value(Role::TextField, &field, None).0, "Find");
    }

    #[test]
    fn unnamed_static_text_is_labelled_by_what_it_says() {
        let text = node("AXStaticText");
        assert_eq!(
            label_and_value(Role::StaticText, &text, Some("3 unread".to_owned())),
            ("3 unread".to_owned(), None)
        );
        let field = node("AXTextField");
        assert_eq!(
            label_and_value(Role::TextField, &field, Some("draft".to_owned())),
            (String::new(), Some("draft".to_owned()))
        );
    }

    #[test]
    fn elements_outside_the_window_or_without_area_are_skipped() {
        let window = Some(rect(0.0, 0.0, 800.0, 600.0));
        assert!(!hidden(Some(rect(10.0, 10.0, 50.0, 20.0)), window));
        assert!(
            hidden(Some(rect(10.0, 4_000.0, 50.0, 20.0)), window),
            "scrolled far below"
        );
        assert!(hidden(Some(rect(10.0, 10.0, 0.0, 20.0)), window), "no area");
        assert!(
            !hidden(None, window),
            "an element with no frame may have children that have one"
        );
        assert!(!hidden(Some(rect(10.0, 10.0, 5.0, 5.0)), None));
    }

    #[test]
    fn a_control_scrolled_out_of_its_scroll_area_is_skipped_though_still_inside_the_window() {
        let window = Some(rect(0.0, 0.0, 800.0, 600.0));
        // A scroll area below a 100-point toolbar.
        let area = rect(0.0, 100.0, 800.0, 500.0);
        let inside = child_clip("AXScrollArea", Some(area), window);
        assert_eq!(inside, Some(area));
        let under_toolbar = Some(rect(10.0, 40.0, 80.0, 20.0));
        assert!(
            !hidden(under_toolbar, window),
            "the window alone would keep it"
        );
        assert!(hidden(under_toolbar, inside), "the scroll area hides it");
        assert!(!hidden(Some(rect(10.0, 140.0, 80.0, 20.0)), inside));
        for role in ["AXWebArea", "AXTable", "AXOutline", "AXList"] {
            assert_eq!(child_clip(role, Some(area), window), Some(area), "{role}");
        }
        assert_eq!(
            child_clip("AXGroup", Some(area), window),
            window,
            "a plain group hides nothing"
        );
        assert_eq!(
            child_clip("AXScrollArea", None, window),
            window,
            "a container with no frame hides nothing"
        );
        let nested = child_clip("AXList", Some(rect(0.0, 500.0, 800.0, 3_000.0)), inside);
        assert_eq!(nested, Some(rect(0.0, 500.0, 800.0, 100.0)));
        let disjoint = child_clip("AXList", Some(rect(0.0, 900.0, 10.0, 10.0)), inside);
        assert!(
            hidden(Some(rect(0.0, 900.0, 10.0, 10.0)), disjoint),
            "nothing inside a container that is itself out of view can be seen"
        );
    }

    #[test]
    fn a_menu_popover_or_sheet_can_be_seen_anywhere_on_the_screen() {
        let window = Some(rect(0.0, 0.0, 300.0, 200.0));
        let screen = Some(rect(0.0, 0.0, 1_440.0, 900.0));
        let item_below_window = Some(rect(20.0, 400.0, 100.0, 20.0));
        for role in ["AXMenu", "AXPopover", "AXSheet"] {
            let clip = own_clip(role, window, screen);
            assert_eq!(clip, screen, "{role}");
            assert!(!hidden(item_below_window, child_clip(role, None, clip)));
        }
        assert_eq!(own_clip("AXButton", window, screen), window);
        assert_eq!(own_clip("AXMenu", window, None), None);
    }

    #[test]
    fn the_screen_is_every_display_together() {
        assert_eq!(bounding([]), None);
        assert_eq!(
            bounding([
                rect(0.0, 0.0, 1_440.0, 900.0),
                rect(-1_920.0, -180.0, 1_920.0, 1_080.0),
                rect(5.0, 5.0, 0.0, 0.0),
            ]),
            Some(rect(-1_920.0, -180.0, 3_360.0, 1_080.0))
        );
    }

    #[test]
    fn a_pointer_aims_at_the_centre_of_what_can_be_seen() {
        let window = Some(rect(0.0, 0.0, 800.0, 600.0));
        // A list whose content runs far below the window.
        let list = rect(100.0, 100.0, 200.0, 10_000.0);
        assert_eq!(
            visible_centre(list, window),
            Some(Point { x: 200.0, y: 350.0 })
        );
        assert_eq!(
            visible_centre(rect(10.0, 10.0, 20.0, 20.0), window),
            Some(Point { x: 20.0, y: 20.0 })
        );
        assert_eq!(
            visible_centre(rect(10.0, 700.0, 20.0, 20.0), window),
            None,
            "nothing of it can be seen"
        );
        assert_eq!(
            visible_centre(rect(10.0, 700.0, 20.0, 20.0), None),
            Some(Point { x: 20.0, y: 710.0 })
        );
        assert_eq!(
            AxError::NotVisible(ElementIndex::new(4).unwrap()).to_string(),
            "element #4 is not visible; scroll it into view first, then look again"
        );
    }

    fn button(label: &str, frame: Option<Rect>) -> Element {
        Element {
            index: ElementIndex::new(1).unwrap(),
            depth: 0,
            role: Role::Button,
            label: label.to_owned(),
            value: None,
            frame,
            enabled: true,
            focused: false,
        }
    }

    #[test]
    fn a_control_renamed_in_place_is_not_the_one_approved() {
        let frame = Some(rect(100.0, 100.0, 80.0, 24.0));
        let approved = button("Continue", frame);
        let seen = |label| Seen {
            role: "AXButton",
            frame,
            label,
        };
        assert!(!changed(&approved, "AXButton", &seen("Continue")));
        assert!(changed(&approved, "AXButton", &seen("Erase")));
        assert!(changed(
            &approved,
            "AXButton",
            &Seen {
                role: "AXCheckBox",
                ..seen("Continue")
            }
        ));
        assert!(changed(
            &approved,
            "AXButton",
            &Seen {
                frame: Some(rect(100.0, 140.0, 80.0, 24.0)),
                ..seen("Continue")
            }
        ));
        let unplaced = button("Continue", None);
        assert!(changed(
            &unplaced,
            "AXButton",
            &Seen {
                frame: None,
                ..seen("Erase")
            }
        ));
    }

    #[test]
    fn the_name_checked_before_acting_is_built_as_the_walk_builds_it() {
        let mut live = node("AXButton");
        live.title = "  Continue ".to_owned();
        live.description = "Go on".to_owned();
        assert_eq!(label_and_value(Role::Button, &live, None).0, "Continue");
    }

    #[test]
    fn a_table_is_walked_through_its_visible_rows_only() {
        let row = || CFString::new("row").as_CFType();
        let mut table = node("AXTable");
        table.children = vec![row(), row(), row(), row()];
        table.visible_rows = vec![row(), row()];
        assert_eq!(table.into_children().len(), 2);

        let mut group = node("AXGroup");
        group.children = vec![row(), row(), row()];
        group.visible_rows = vec![row()];
        assert_eq!(
            group.into_children().len(),
            3,
            "only tables and outlines list rows"
        );

        let mut list = node("AXList");
        list.children = vec![row(), row(), row()];
        list.visible_children = vec![row()];
        assert_eq!(list.into_children().len(), 1);
    }

    #[test]
    fn an_element_that_moved_by_more_than_a_point_is_not_the_same_place() {
        let before = rect(100.0, 100.0, 80.0, 24.0);
        assert!(same_place(before, rect(100.5, 99.5, 80.0, 24.0)));
        assert!(!same_place(before, rect(100.0, 130.0, 80.0, 24.0)));
        assert!(!same_place(before, rect(100.0, 100.0, 120.0, 24.0)));
    }

    #[test]
    fn failures_become_errors_a_planner_can_act_on() {
        let index = ElementIndex::new(7).unwrap();
        assert_eq!(
            failure(ax_error::INVALID_ELEMENT, index, "press", "f"),
            AxError::StaleElement(index)
        );
        assert_eq!(
            failure(ax_error::ACTION_UNSUPPORTED, index, "press", "f"),
            AxError::Unsupported {
                index,
                operation: "press"
            }
        );
        assert_eq!(
            failure(ax_error::API_DISABLED, index, "press", "f"),
            AxError::NotTrusted
        );
        assert_eq!(
            failure(ax_error::CANNOT_COMPLETE, index, "read", "f"),
            AxError::NotResponding
        );
        assert_eq!(
            failure(-25_200, index, "press", "f"),
            AxError::Api {
                call: "f",
                code: -25_200
            }
        );
        assert_eq!(
            AxError::StaleElement(index).to_string(),
            "element #7 changed since the snapshot; take a new snapshot"
        );
    }

    #[test]
    fn values_are_shown_as_short_text() {
        assert_eq!(
            display(&CFString::new("hello").as_CFType()),
            Some("hello".to_owned())
        );
        assert_eq!(
            display(&CFBoolean::true_value().as_CFType()),
            Some("on".to_owned())
        );
        assert_eq!(
            display(&CFNumber::from(3_i64).as_CFType()),
            Some("3".to_owned())
        );
        let long = "x".repeat(MAX_VALUE_CHARACTERS * 2);
        assert_eq!(
            display(&CFString::new(&long).as_CFType()).map(|text| text.chars().count()),
            Some(MAX_VALUE_CHARACTERS)
        );
        assert_eq!(
            display(&CFArray::<CFString>::from_CFTypes(&[]).as_CFType()),
            None
        );
    }

    #[test]
    fn an_action_the_application_answers_late_is_done_not_failed() {
        let index = ElementIndex::new(2).unwrap();
        assert_eq!(acted(ax_error::SUCCESS, index, "press", "f"), Ok(()));
        assert_eq!(
            acted(ax_error::CANNOT_COMPLETE, index, "press", "f"),
            Ok(()),
            "a press that opened a menu is answered only after the timeout"
        );
        assert_eq!(
            acted(ax_error::ACTION_UNSUPPORTED, index, "press", "f"),
            Err(AxError::Unsupported {
                index,
                operation: "press"
            })
        );
        assert_eq!(
            acted(ax_error::INVALID_ELEMENT, index, "set", "f"),
            Err(AxError::StaleElement(index))
        );
    }

    #[test]
    fn nothing_acts_once_the_user_takes_over_during_the_check() {
        let switch = KillSwitch::new();
        let gate = Gate::new(&switch, switch.current());
        let acted = Cell::new(false);
        let result = act_after_check(
            &gate,
            || {
                // The user takes over while the element is being read back.
                switch.trip();
                Ok(())
            },
            |()| {
                acted.set(true);
                ax_error::SUCCESS
            },
            |_| Ok(()),
        );
        assert_eq!(result, Err(AxError::Cancelled));
        assert!(!acted.get(), "the action must not be sent");

        let open = Gate::new(&switch, switch.current());
        let result = act_after_check(
            &open,
            || Ok(()),
            |()| {
                acted.set(true);
                ax_error::CANNOT_COMPLETE
            },
            acted_code,
        );
        assert_eq!(result, Ok(()));
        assert!(acted.get());

        let failed: Result<(), AxError> =
            act_after_check(&open, || Err(AxError::NoSnapshot), |()| 0, |_| Ok(()));
        assert_eq!(failed, Err(AxError::NoSnapshot));
    }

    fn acted_code(code: AXError) -> Result<(), AxError> {
        acted(
            code,
            ElementIndex::new(1).ok_or(AxError::NoSnapshot)?,
            "press",
            "f",
        )
    }

    #[test]
    fn a_window_that_cannot_be_read_is_an_application_not_responding() {
        assert_eq!(
            window_unreadable(ax_error::CANNOT_COMPLETE),
            AxError::NotResponding
        );
        assert_eq!(window_unreadable(-25_200), AxError::NotResponding);
        assert_eq!(
            window_unreadable(ax_error::API_DISABLED),
            AxError::NotTrusted
        );
        assert!(
            AxError::NotResponding
                .to_string()
                .contains("not responding; wait a moment, then try again")
        );
    }

    #[test]
    fn looking_for_a_window_reports_the_real_failure_not_a_missing_window() {
        assert_eq!(
            read_error(ax_error::CANNOT_COMPLETE),
            AxError::NotResponding
        );
        assert_eq!(read_error(ax_error::API_DISABLED), AxError::NotTrusted);
        assert_eq!(
            read_error(-25_200),
            AxError::Api {
                call: "AXUIElementCopyAttributeValue",
                code: -25_200
            }
        );
        assert!(ends_search(ax_error::CANNOT_COMPLETE));
        assert!(ends_search(ax_error::API_DISABLED));
        assert!(!ends_search(-25_200), "another attribute may still work");
    }

    #[test]
    fn the_time_budget_is_checked_between_the_calls_before_the_walk() {
        let clock = ManualClock::new(Nanos::ZERO);
        let deadline = Nanos::ZERO.after(Duration::from_millis(150));
        assert_eq!(in_time(&clock, deadline), Ok(()));
        clock.advance(Duration::from_millis(250));
        assert_eq!(in_time(&clock, deadline), Err(AxError::NotResponding));
    }

    #[test]
    fn text_with_half_a_surrogate_pair_is_read_without_panicking() {
        let units = [0x0041_u16, 0xD83D, 0x0042];
        let length = CFIndex::try_from(units.len()).unwrap();
        // SAFETY: `units` holds `length` units for the duration of the call,
        // and the default allocator is null.
        let raw = unsafe {
            core_foundation_sys::string::CFStringCreateWithCharacters(
                ptr::null(),
                units.as_ptr(),
                length,
            )
        };
        assert!(!raw.is_null());
        // SAFETY: `raw` is non-null and was just created for this test, which owns it.
        let broken = unsafe { CFString::wrap_under_create_rule(raw) };
        assert_eq!(text_of(&broken, usize::MAX), "A\u{FFFD}B");
        assert_eq!(text_of(&broken, 1), "A");
        assert_eq!(string(&broken.as_CFType()), Some("A\u{FFFD}B".to_owned()));
        assert_eq!(display(&broken.as_CFType()), Some("A\u{FFFD}B".to_owned()));
    }

    #[test]
    fn acting_before_any_snapshot_is_an_error() {
        let accessibility = Accessibility::new();
        let switch = KillSwitch::new();
        let gate = Gate::new(&switch, switch.current());
        let index = ElementIndex::new(1).unwrap();
        assert_eq!(accessibility.press(&gate, index), Err(AxError::NoSnapshot));
        assert_eq!(accessibility.focus(&gate, index), Err(AxError::NoSnapshot));
        assert_eq!(accessibility.aim(index), Err(AxError::NoSnapshot));
        assert!(accessibility.current().is_none());
    }

    #[test]
    fn a_failed_reading_leaves_no_earlier_element_addressable() {
        if crate::permission::accessibility_granted() {
            return;
        }
        let mut accessibility = Accessibility::new();
        let earlier = Snapshot {
            id: 1,
            taken_at: Nanos::ZERO,
            pid: 1,
            window_title: "Mail".to_owned(),
            window_frame: None,
            elements: vec![button("Send", None)],
            stats: SnapshotStats::default(),
        };
        accessibility.taken = Some(Taken {
            snapshot: earlier,
            handles: vec![CFString::new("a stand-in for an element").as_CFType()],
            roles: vec!["AXButton".to_owned()],
            clips: vec![None],
        });
        assert!(accessibility.current().is_some());
        let reading = accessibility.snapshot(
            Subject::Frontmost,
            &SnapshotOptions::default(),
            &ManualClock::new(Nanos::ZERO),
        );
        assert_eq!(reading.err(), Some(AxError::NotTrusted));
        assert!(accessibility.current().is_none());
        assert_eq!(
            accessibility.aim(ElementIndex::new(1).unwrap()),
            Err(AxError::NoSnapshot)
        );
    }

    #[test]
    fn a_snapshot_without_permission_says_how_to_grant_it() {
        if crate::permission::accessibility_granted() {
            return;
        }
        let mut accessibility = Accessibility::new();
        let error = accessibility
            .snapshot(
                Subject::Frontmost,
                &SnapshotOptions::default(),
                &ManualClock::new(Nanos::ZERO),
            )
            .unwrap_err();
        assert_eq!(error, AxError::NotTrusted);
        assert!(error.to_string().contains("Privacy & Security"), "{error}");
    }

    #[test]
    #[ignore = "needs Accessibility permission"]
    fn the_frontmost_window_reads_as_elements_within_the_budget() {
        let clock = ManualClock::new(Nanos::ZERO);
        let mut accessibility = Accessibility::new();
        let snapshot = accessibility
            .snapshot(Subject::Frontmost, &SnapshotOptions::default(), &clock)
            .unwrap();
        assert!(!snapshot.elements.is_empty());
        for (offset, element) in snapshot.elements.iter().enumerate() {
            assert_eq!(element.index.offset(), offset);
        }
        assert!(snapshot.stats.round_trips >= snapshot.stats.nodes_visited);
    }
}
