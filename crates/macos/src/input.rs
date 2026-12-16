//! Synthetic input: the keys, clicks and scrolls Highdive posts.
//!
//! Two rules shape everything here.
//!
//! The kill switch is consulted immediately before every single event that
//! presses something. Anything pressed is then released unconditionally, so
//! a takeover in the middle of a click or a key stroke can never leave a
//! button or a key held down.
//!
//! Every event is stamped with [`EVENT_TAG`], which is how the input monitor
//! tells Highdive's own input from the user's. Without it the agent would
//! interrupt itself on its first keystroke.

use core::{ffi::c_void, iter, marker::PhantomData, ptr, time::Duration};
use std::collections::BTreeMap;

use core_foundation::{
    base::{CFType, TCFType},
    data::CFData,
    runloop::{CFRunLoop, kCFRunLoopDefaultMode},
};
use highdive_core::kill::KillSwitch;
use highdive_proto::{ClickCount, Direction, Epoch, Key, KeyChord, Modifiers, MouseButton, Point};
use thiserror::Error;

use crate::sys::{
    self, CGEventRef, CGEventSourceRef, CGPoint, event_field, event_flag, event_type,
};

/// Stamped on every event Highdive posts. The bytes spell "HDIV".
pub const EVENT_TAG: i64 = 0x4844_4956;

/// Most UTF-16 units one keyboard event carries as text. The system
/// truncates longer strings without saying so.
const MAX_TEXT_UNITS: usize = 20;

/// Virtual key codes that address a physical key, from 0 to this.
const HIGHEST_KEY_CODE: u16 = 127;

/// The Shift bit of a Carbon modifier state (`shiftKey` in `Events.h`),
/// shifted down as `UCKeyTranslate` wants it.
const SHIFT_KEY_STATE: u32 = 0x02;

/// The Command bit of a Carbon modifier state (`cmdKey` in `Events.h`),
/// shifted down the same way.
const COMMAND_KEY_STATE: u32 = 0x01;

/// Virtual key codes of the numeric keypad, from `Events.h`: decimal,
/// multiply, plus, clear, divide, enter, minus, equals, 0 to 9, and the JIS
/// keypad comma.
const KEYPAD_KEYS: [u16; 19] = [
    0x41, 0x43, 0x45, 0x47, 0x4B, 0x4C, 0x4E, 0x51, 0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59,
    0x5B, 0x5C, 0x5F,
];

/// The event flags a chord decides. Every other bit of a new key event is
/// left as the system set it, such as the function-key and keypad bits it
/// puts on arrow, paging and function keys.
const CHORD_FLAGS: u64 = event_flag::ALPHA_SHIFT
    | event_flag::SHIFT
    | event_flag::CONTROL
    | event_flag::ALTERNATE
    | event_flag::COMMAND;

/// Most lines one scroll event carries.
///
/// The header (`CGRemoteOperation.h`) calls values from -10 to 10 typical
/// and warns that large ones may have unexpected results; above 32,767 the
/// event's line count wraps and points the other way. A longer scroll is
/// posted as several events.
const LINES_PER_EVENT: u16 = 10;

/// Permission to act under one kill-switch generation.
#[derive(Debug, Clone, Copy)]
pub struct Gate<'a> {
    switch: &'a KillSwitch,
    epoch: Epoch,
}

impl<'a> Gate<'a> {
    /// A gate that is open for as long as `switch` stays at `epoch`.
    #[must_use]
    pub const fn new(switch: &'a KillSwitch, epoch: Epoch) -> Self {
        Self { switch, epoch }
    }

    /// Whether acting is still allowed.
    #[must_use]
    pub fn permits(&self) -> bool {
        self.switch.permits(self.epoch)
    }
}

/// Why input could not be posted.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum InputError {
    /// The kill switch advanced: the user took over or asked for a stop.
    #[error("cancelled because the user took over")]
    Cancelled,
    /// The system would not create an event source.
    #[error("the system refused to create an input event source")]
    SourceUnavailable,
    /// The system would not create an event.
    #[error("the system refused to create an input event")]
    EventUnavailable,
    /// The keyboard layout in use cannot produce this character with one key.
    #[error("the current keyboard layout has no key for `{0}`; type it as text instead")]
    NoKeyFor(char),
    /// There is no such function key.
    #[error("F{0} is not a key; function keys run from F1 to F20")]
    NoSuchFunctionKey(u8),
    /// Something that macOS allows only on the main thread was asked for on
    /// another one.
    #[error(
        "the keyboard layout and the secure input state can be read only on the main thread; create and use the hands there"
    )]
    NotMainThread,
}

/// Proof that the code holding it runs on the process's main thread.
///
/// The Text Input Sources functions, `LMGetKbdType` and
/// `IsSecureEventInputEnabled` are not thread safe, and for an application
/// must be called on the main thread. Every call of them takes one of these.
#[derive(Debug)]
pub(crate) struct MainThread {
    /// Not `Send`: the proof holds only on the thread that made it.
    _here: PhantomData<*const ()>,
}

impl MainThread {
    /// Checks that the calling thread is the main thread.
    pub(crate) fn check() -> Result<Self, InputError> {
        // SAFETY: the function takes no arguments and only reports which
        // thread is calling it.
        let main = unsafe { libc::pthread_main_np() };
        if main == 1 {
            Ok(Self { _here: PhantomData })
        } else {
            Err(InputError::NotMainThread)
        }
    }
}

/// Whether some application has secure keyboard entry on.
///
/// While it is on, as it is when a password field has focus or a terminal's
/// Secure Keyboard Entry is enabled, keys go only to the application with
/// focus, and the input monitor cannot see the user pressing one.
///
/// # Errors
///
/// Returns [`InputError::NotMainThread`] when called on any other thread.
pub fn secure_input_enabled() -> Result<bool, InputError> {
    let _main = MainThread::check()?;
    // SAFETY: the function is not thread safe; `_main` proves this is the
    // main thread, the only thread Highdive calls it from.
    let enabled = unsafe { sys::IsSecureEventInputEnabled() };
    Ok(enabled != 0)
}

/// The key to press for something, on the keyboard layout in use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stroke {
    code: u16,
    /// Whether Shift must be held to get the character.
    shift: bool,
}

/// Which key produces which character on one keyboard layout.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Tables {
    /// What each key types on its own and with Shift.
    plain: BTreeMap<char, Stroke>,
    /// What each key types with Command held, and with Command and Shift.
    /// Layouts carry a separate table for this: on "Dvorak - QWERTY
    /// Command" it is QWERTY, and on Russian or Greek it holds Latin letters.
    command: BTreeMap<char, Stroke>,
}

impl Tables {
    /// Builds both tables by asking what every key types under a Carbon
    /// modifier state (`0`, [`SHIFT_KEY_STATE`], [`COMMAND_KEY_STATE`] or both).
    ///
    /// Within a table a character goes to the first key found, asking the
    /// main block before the numeric keypad and, on each, unshifted before
    /// Shift. So a character found both ways is typed without Shift, and one
    /// on both the main block and the keypad is typed on the main block,
    /// where shortcuts expect it.
    fn from_translation(translate: impl Fn(u16, u32) -> Option<char>) -> Self {
        let table = |base: u32| {
            let main = || (0..=HIGHEST_KEY_CODE).filter(|code| !KEYPAD_KEYS.contains(code));
            let keypad = || KEYPAD_KEYS.into_iter();
            let passes = main()
                .map(|code| (code, false))
                .chain(main().map(|code| (code, true)))
                .chain(keypad().map(|code| (code, false)))
                .chain(keypad().map(|code| (code, true)));
            let mut characters = BTreeMap::new();
            for (code, shift) in passes {
                let state = if shift { base | SHIFT_KEY_STATE } else { base };
                let typed = translate(code, state)
                    .filter(|character| !character.is_control() && !character.is_whitespace());
                if let Some(character) = typed {
                    characters
                        .entry(character)
                        .or_insert(Stroke { code, shift });
                }
            }
            characters
        };
        Self {
            plain: table(0),
            command: table(COMMAND_KEY_STATE),
        }
    }

    /// Reads both tables from a layout's data.
    fn read(data: &CFData, keyboard_type: u32) -> Self {
        let layout = data.bytes().as_ptr().cast::<c_void>();
        Self::from_translation(|code, state| translate(layout, keyboard_type, code, state))
    }
}

/// What a chord's keys are resolved against.
///
/// Shortcuts are defined by the character on the key, not the key's position:
/// on a French keyboard the key in the position of the American Q types A, so
/// a table of American positions would turn "select all" into "quit".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Layout {
    /// The layout the user is typing with.
    current: Tables,
    /// The ASCII-capable layout macOS keeps behind it, for shortcuts on a
    /// layout that has no Latin letters at all.
    ascii: Tables,
}

impl Layout {
    /// Reads the layouts behind `sources`.
    ///
    /// Some input methods have no layout data of their own; the
    /// ASCII-capable layout behind them is then the one in use.
    fn read(sources: &Sources, main: &MainThread) -> Self {
        // SAFETY: the function is not thread safe; `main` proves this is the
        // main thread, the only thread Highdive calls it from.
        let keyboard_type = u32::from(unsafe { sys::LMGetKbdType() });
        let tables = |source: &Option<CFType>| {
            source
                .as_ref()
                .and_then(|source| layout_data(source, main))
                .map(|data| Tables::read(&data, keyboard_type))
        };
        let ascii = tables(&sources.ascii).unwrap_or_default();
        let current = tables(&sources.current).unwrap_or_else(|| ascii.clone());
        Self { current, ascii }
    }

    /// The key to press for `key` in a chord that holds `modifiers`.
    ///
    /// A chord with Command or Control is a shortcut, so its character is
    /// looked up as the application will read it: in the Command table, then
    /// the plain table, and last in the ASCII-capable layout. Any other
    /// chord types its character, so only the plain table of the layout in
    /// use will do.
    fn stroke(&self, key: Key, modifiers: Modifiers) -> Result<Stroke, InputError> {
        let Key::Char(character) = key else {
            return named(key);
        };
        let shortcut =
            modifiers.contains(Modifiers::COMMAND) || modifiers.contains(Modifiers::CONTROL);
        let found = if shortcut {
            [
                &self.current.command,
                &self.current.plain,
                &self.ascii.command,
                &self.ascii.plain,
            ]
            .into_iter()
            .find_map(|table| table.get(&character).copied())
        } else {
            self.current.plain.get(&character).copied()
        };
        found.ok_or(InputError::NoKeyFor(character))
    }
}

/// The key for anything but a character, which is the same on every layout.
fn named(key: Key) -> Result<Stroke, InputError> {
    let fixed = |code| Ok(Stroke { code, shift: false });
    match key {
        Key::Char(character) => Err(InputError::NoKeyFor(character)),
        Key::Return => fixed(0x24),
        Key::Tab => fixed(0x30),
        Key::Space => fixed(0x31),
        Key::Delete => fixed(0x33),
        Key::Escape => fixed(0x35),
        Key::ForwardDelete => fixed(0x75),
        Key::Home => fixed(0x73),
        Key::End => fixed(0x77),
        Key::PageUp => fixed(0x74),
        Key::PageDown => fixed(0x79),
        Key::Left => fixed(0x7B),
        Key::Right => fixed(0x7C),
        Key::Down => fixed(0x7D),
        Key::Up => fixed(0x7E),
        Key::Function(number) => usize::from(number)
            .checked_sub(1)
            .and_then(|offset| FUNCTION_KEYS.get(offset))
            .map(|&code| Stroke { code, shift: false })
            .ok_or(InputError::NoSuchFunctionKey(number)),
    }
}

/// Virtual key codes of F1 through F20, from `Events.h`.
const FUNCTION_KEYS: [u16; 20] = [
    0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F, 0x69, 0x6B, 0x71, 0x6A,
    0x40, 0x4F, 0x50, 0x5A,
];

/// The input sources a layout was read from, which say whether it is still
/// the one in force.
#[derive(Debug, PartialEq)]
struct Sources {
    current: Option<CFType>,
    ascii: Option<CFType>,
}

impl Sources {
    /// The input sources in force now.
    fn current(main: &MainThread) -> Self {
        Self {
            current: copy_source(sys::TISCopyCurrentKeyboardLayoutInputSource, main),
            ascii: copy_source(
                sys::TISCopyCurrentASCIICapableKeyboardLayoutInputSource,
                main,
            ),
        }
    }
}

/// A layout together with what it was read from.
#[derive(Debug)]
struct Cached<S, L> {
    sources: S,
    layout: L,
}

/// The layout for `sources`: the cached one if it was read from the same
/// sources, a fresh reading otherwise.
fn refreshed<S: PartialEq, L>(
    cached: Option<Cached<S, L>>,
    sources: S,
    read: impl FnOnce(&S) -> L,
) -> Cached<S, L> {
    match cached {
        Some(cached) if cached.sources == sources => cached,
        Some(_) | None => Cached {
            layout: read(&sources),
            sources,
        },
    }
}

/// Where a synthesizer finds its keyboard layout.
#[derive(Debug)]
enum Keyboard {
    /// The layout in force on this Mac, read again whenever the input
    /// source has changed since the last chord.
    System(Option<Cached<Sources, Layout>>),
    /// A layout given up front, which never changes.
    #[cfg(test)]
    Fixed(Layout),
}

impl Keyboard {
    /// The layout in force now.
    fn layout(&mut self) -> Result<&Layout, InputError> {
        match self {
            Self::System(cached) => {
                let main = MainThread::check()?;
                // Text Input Sources may learn that the user switched layout
                // only from a notification delivered through this thread's
                // run loop, which nothing else runs while the hands wait for
                // work. One pass handles whatever is pending, and returns at
                // once when nothing is.
                // SAFETY: the constant is initialised by the system before
                // any code of ours runs and is never written to.
                let mode = unsafe { kCFRunLoopDefaultMode };
                let _ = CFRunLoop::run_in_mode(mode, Duration::ZERO, false);
                let sources = Sources::current(&main);
                let fresh = refreshed(cached.take(), sources, |sources| {
                    Layout::read(sources, &main)
                });
                Ok(&cached.insert(fresh).layout)
            }
            #[cfg(test)]
            Self::Fixed(layout) => Ok(layout),
        }
    }

    /// The layout last read, without reading it again.
    fn last(&self) -> Option<&Layout> {
        match self {
            Self::System(cached) => cached.as_ref().map(|cached| &cached.layout),
            #[cfg(test)]
            Self::Fixed(layout) => Some(layout),
        }
    }
}

/// A new reference to an input source, if there is one.
fn copy_source(
    copy: unsafe extern "C" fn() -> sys::TISInputSourceRef,
    _main: &MainThread,
) -> Option<CFType> {
    // SAFETY: the function takes no arguments and returns either null or a
    // new input source that this call owns; it is not thread safe, and
    // `_main` proves this is the main thread, the only one that calls it.
    let source = unsafe { copy() };
    if source.is_null() {
        return None;
    }
    // SAFETY: `source` is non-null and owned by this call.
    Some(unsafe { CFType::wrap_under_create_rule(source.cast_const()) })
}

/// The layout data of an input source, if it has any.
fn layout_data(source: &CFType, _main: &MainThread) -> Option<CFData> {
    // SAFETY: the constant is initialised by the system before any code
    // of ours runs and is never written to.
    let key = unsafe { sys::TIS_PROPERTY_UNICODE_KEY_LAYOUT_DATA };
    // SAFETY: `source` is a live input source and `key` a live string; the
    // function is not thread safe, and `_main` proves this is the main
    // thread, the only one that calls it.
    let data = unsafe { sys::TISGetInputSourceProperty(source.as_CFTypeRef().cast_mut(), key) };
    if data.is_null() {
        return None;
    }
    // SAFETY: for this key the property is a `CFData` owned by the input
    // source; the get rule takes a reference of our own, so it outlives
    // `source`.
    Some(unsafe { CFData::wrap_under_get_rule(data.cast_const().cast()) })
}

/// The single character a key types on a layout under a Carbon modifier
/// state, if it types exactly one.
fn translate(layout: *const c_void, keyboard_type: u32, code: u16, state: u32) -> Option<char> {
    let mut dead_keys = 0;
    let mut length = 0;
    let mut typed = [0_u16; 4];
    // SAFETY: `layout` points at layout data the caller keeps alive, and the
    // three out-parameters are valid for the lengths given.
    let status = unsafe {
        sys::UCKeyTranslate(
            layout,
            code,
            sys::KEY_ACTION_DISPLAY,
            state,
            keyboard_type,
            sys::KEY_TRANSLATE_NO_DEAD_KEYS,
            &raw mut dead_keys,
            4,
            &raw mut length,
            typed.as_mut_ptr(),
        )
    };
    let [first, ..] = typed;
    (status == 0 && length == 1)
        .then(|| char::from_u32(u32::from(first)))
        .flatten()
}

/// One step of typing text.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
    /// Characters delivered as text, in UTF-16.
    Text(Vec<u16>),
    /// A key that applications treat as a key, not as a character.
    Key(Key),
}

/// Splits text into events' worth of characters.
///
/// Line breaks and tabs become key presses, because that is what applications
/// listen for. A pair of UTF-16 units that forms one character is never split.
fn pieces(text: &str) -> Vec<Piece> {
    fn flush(units: &mut Vec<u16>, out: &mut Vec<Piece>) {
        if !units.is_empty() {
            out.push(Piece::Text(core::mem::take(units)));
        }
    }

    let mut out = Vec::new();
    let mut units = Vec::new();
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        let key = match character {
            '\r' if characters.peek() == Some(&'\n') => continue,
            '\n' | '\r' => Some(Key::Return),
            '\t' => Some(Key::Tab),
            _ => None,
        };
        if let Some(key) = key {
            flush(&mut units, &mut out);
            out.push(Piece::Key(key));
            continue;
        }
        if units.len() + character.len_utf16() > MAX_TEXT_UNITS {
            flush(&mut units, &mut out);
        }
        let mut encoded = [0; 2];
        units.extend_from_slice(character.encode_utf16(&mut encoded));
    }
    flush(&mut units, &mut out);
    out
}

/// The event flags for a set of modifiers.
fn flags_of(modifiers: Modifiers) -> u64 {
    [
        (Modifiers::COMMAND, event_flag::COMMAND),
        (Modifiers::CONTROL, event_flag::CONTROL),
        (Modifiers::OPTION, event_flag::ALTERNATE),
        (Modifiers::SHIFT, event_flag::SHIFT),
        (Modifiers::FUNCTION, event_flag::SECONDARY_FN),
    ]
    .into_iter()
    .filter(|&(modifier, _)| modifiers.contains(modifier))
    .fold(0, |flags, (_, flag)| flags | flag)
}

/// The flags for a key event: the chord's modifiers in place of whatever
/// modifiers `created` holds, and every other bit of `created` kept.
///
/// When it creates a key event the system marks arrow, paging and function
/// keys with the function-key bit, and the arrows also with the keypad bit.
/// Shortcuts such as Control-Left are registered with those bits, so a chord
/// that replaced the whole word would no longer match them.
const fn merged_flags(created: u64, chord: u64) -> u64 {
    (created & !CHORD_FLAGS) | chord
}

/// How many lines each event of a scroll of `lines` carries, in order.
fn scroll_steps(lines: u32) -> impl Iterator<Item = u16> {
    let per_event = u32::from(LINES_PER_EVENT);
    let whole = usize::try_from(lines / per_event).unwrap_or(usize::MAX);
    let rest = u16::try_from(lines % per_event).unwrap_or(0);
    iter::repeat_n(LINES_PER_EVENT, whole).chain((rest > 0).then_some(rest))
}

/// The vertical and horizontal wheel movement for one scroll event.
///
/// A positive vertical value moves the view toward the top of the content.
fn wheel_deltas(direction: Direction, lines: u16) -> (i32, i32) {
    let amount = i32::from(lines);
    match direction {
        Direction::Up => (amount, 0),
        Direction::Down => (-amount, 0),
        Direction::Left => (0, amount),
        Direction::Right => (0, -amount),
    }
}

/// An input event this process created and owns.
struct Event(CFType);

impl Event {
    /// Takes ownership of a newly created event and stamps it as ours.
    fn adopt(raw: CGEventRef) -> Result<Self, InputError> {
        if raw.is_null() {
            return Err(InputError::EventUnavailable);
        }
        // SAFETY: `raw` is non-null and was just created for this call, which owns it.
        let event = Self(unsafe { CFType::wrap_under_create_rule(raw.cast_const()) });
        event.set(event_field::SOURCE_USER_DATA, EVENT_TAG);
        Ok(event)
    }

    fn raw(&self) -> CGEventRef {
        self.0.as_CFTypeRef().cast_mut()
    }

    fn set(&self, field: u32, value: i64) {
        // SAFETY: `self` holds a live event.
        unsafe { sys::CGEventSetIntegerValueField(self.raw(), field, value) }
    }

    fn flags(&self) -> u64 {
        // SAFETY: `self` holds a live event.
        unsafe { sys::CGEventGetFlags(self.raw()) }
    }

    fn set_flags(&self, flags: u64) {
        // SAFETY: `self` holds a live event.
        unsafe { sys::CGEventSetFlags(self.raw(), flags) }
    }

    fn set_text(&self, units: &[u16]) {
        let length = libc::c_ulong::try_from(units.len()).unwrap_or(0);
        // SAFETY: `self` holds a live event and `units` is valid for `length` units.
        unsafe { sys::CGEventKeyboardSetUnicodeString(self.raw(), length, units.as_ptr()) }
    }
}

/// Posts keyboard and mouse input.
pub struct Synthesizer {
    source: CFType,
    keyboard: Keyboard,
}

impl core::fmt::Debug for Synthesizer {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Synthesizer")
            .field("mapped_characters", &self.mapped_characters())
            .finish_non_exhaustive()
    }
}

impl Synthesizer {
    /// Prepares to post input, reading the keyboard layout in use.
    ///
    /// Call this on the main thread: macOS allows the keyboard layout to be
    /// read nowhere else. Use the synthesizer on that thread too, because
    /// every chord on a character key reads the layout again if the user has
    /// switched it since.
    ///
    /// # Errors
    ///
    /// Returns [`InputError::NotMainThread`] on any other thread, and
    /// [`InputError::SourceUnavailable`] if the system will not create an
    /// event source.
    pub fn new() -> Result<Self, InputError> {
        let mut keyboard = Keyboard::System(None);
        keyboard.layout()?;
        Self::with_keyboard(keyboard)
    }

    fn with_keyboard(keyboard: Keyboard) -> Result<Self, InputError> {
        // A private source keeps our modifier state apart from the keys the
        // user is physically holding.
        // SAFETY: creating an event source has no preconditions.
        let source = unsafe { sys::CGEventSourceCreate(sys::EVENT_SOURCE_STATE_PRIVATE) };
        if source.is_null() {
            return Err(InputError::SourceUnavailable);
        }
        // SAFETY: `source` is non-null and was just created for this call, which owns it.
        let source = unsafe { CFType::wrap_under_create_rule(source.cast_const()) };
        let synthesizer = Self { source, keyboard };
        // SAFETY: the synthesizer holds a live event source.
        unsafe { sys::CGEventSourceSetUserData(synthesizer.source(), EVENT_TAG) };
        // By default the system ignores the user's own keyboard and mouse for
        // a quarter of a second after a synthetic event. The user's input
        // always wins here, so that is switched off.
        // SAFETY: the synthesizer holds a live event source.
        unsafe { sys::CGEventSourceSetLocalEventsSuppressionInterval(synthesizer.source(), 0.0) };
        Ok(synthesizer)
    }

    /// How many characters the keyboard layout last read can type with one key.
    ///
    /// Zero means the layout could not be read, and key chords on character
    /// keys will fail.
    #[must_use]
    pub fn mapped_characters(&self) -> usize {
        self.keyboard
            .last()
            .map_or(0, |layout| layout.current.plain.len())
    }

    /// Where the pointer is.
    ///
    /// # Errors
    ///
    /// Returns [`InputError::EventUnavailable`] if the system will not say.
    pub fn pointer() -> Result<Point, InputError> {
        // SAFETY: a null source is documented to mean the current state.
        let event = Event::adopt(unsafe { sys::CGEventCreate(ptr::null_mut()) })?;
        // SAFETY: `event` is a live event.
        let location = unsafe { sys::CGEventGetLocation(event.raw()) };
        Ok(Point {
            x: location.x,
            y: location.y,
        })
    }

    /// Moves the pointer to `at` and clicks.
    ///
    /// # Errors
    ///
    /// Returns [`InputError::Cancelled`] if the gate closes; a button that is
    /// already down is still released.
    pub fn click(
        &self,
        gate: &Gate<'_>,
        at: Point,
        button: MouseButton,
        count: ClickCount,
    ) -> Result<(), InputError> {
        let (down, up, code) = match button {
            MouseButton::Left => (
                event_type::LEFT_MOUSE_DOWN,
                event_type::LEFT_MOUSE_UP,
                sys::MOUSE_BUTTON_LEFT,
            ),
            MouseButton::Right => (
                event_type::RIGHT_MOUSE_DOWN,
                event_type::RIGHT_MOUSE_UP,
                sys::MOUSE_BUTTON_RIGHT,
            ),
            MouseButton::Middle => (
                event_type::OTHER_MOUSE_DOWN,
                event_type::OTHER_MOUSE_UP,
                sys::MOUSE_BUTTON_CENTER,
            ),
        };
        Self::post(
            gate,
            &self.mouse(event_type::MOUSE_MOVED, at, sys::MOUSE_BUTTON_LEFT)?,
        )?;
        for click in 1..=i64::from(count.get()) {
            // Both halves exist before either is posted, so a press can
            // always be followed by its release.
            let press = self.mouse(down, at, code)?;
            let release = self.mouse(up, at, code)?;
            press.set(event_field::MOUSE_CLICK_STATE, click);
            release.set(event_field::MOUSE_CLICK_STATE, click);
            Self::post(gate, &press)?;
            Self::post_release(&release);
        }
        Ok(())
    }

    /// Presses a key chord.
    ///
    /// A character is looked up on the keyboard layout in force at this
    /// moment, so it must be called on the main thread like [`Self::new`].
    ///
    /// # Errors
    ///
    /// Returns [`InputError::NoKeyFor`] if the keyboard layout has no key for
    /// the chord's character, [`InputError::NotMainThread`] if a character
    /// chord is pressed on any other thread, and [`InputError::Cancelled`] if
    /// the gate closes.
    pub fn key(&mut self, gate: &Gate<'_>, chord: KeyChord) -> Result<(), InputError> {
        let stroke = if let Key::Char(_) = chord.key {
            self.keyboard.layout()?.stroke(chord.key, chord.modifiers)?
        } else {
            named(chord.key)?
        };
        let shift = if stroke.shift { event_flag::SHIFT } else { 0 };
        let flags = flags_of(chord.modifiers) | shift;
        let press = self.key_event(stroke.code, true)?;
        let release = self.key_event(stroke.code, false)?;
        for event in [&press, &release] {
            event.set_flags(merged_flags(event.flags(), flags));
        }
        Self::post(gate, &press)?;
        Self::post_release(&release);
        Ok(())
    }

    /// Types text into whatever has keyboard focus.
    ///
    /// The text is delivered as characters, so it does not depend on the
    /// keyboard layout.
    ///
    /// # Errors
    ///
    /// Returns [`InputError::Cancelled`] if the gate closes part way; what
    /// was typed before that stays typed.
    pub fn type_text(&mut self, gate: &Gate<'_>, text: &str) -> Result<(), InputError> {
        for piece in pieces(text) {
            match piece {
                Piece::Key(key) => self.key(gate, KeyChord::bare(key))?,
                Piece::Text(units) => {
                    let press = self.key_event(0, true)?;
                    let release = self.key_event(0, false)?;
                    for event in [&press, &release] {
                        event.set_flags(0);
                        event.set_text(&units);
                    }
                    Self::post(gate, &press)?;
                    Self::post_release(&release);
                }
            }
        }
        Ok(())
    }

    /// Scrolls by `lines`, at `at` if given and under the pointer otherwise.
    ///
    /// A long scroll is posted as several events of a few lines each, and
    /// the gate is consulted before every one.
    ///
    /// # Errors
    ///
    /// Returns [`InputError::Cancelled`] if the gate closes; the lines
    /// scrolled before that stay scrolled.
    pub fn scroll(
        &self,
        gate: &Gate<'_>,
        at: Option<Point>,
        direction: Direction,
        lines: u32,
    ) -> Result<(), InputError> {
        if let Some(at) = at {
            // Scrolling goes to whatever is under the pointer.
            Self::post(
                gate,
                &self.mouse(event_type::MOUSE_MOVED, at, sys::MOUSE_BUTTON_LEFT)?,
            )?;
        }
        for step in scroll_steps(lines) {
            let (vertical, horizontal) = wheel_deltas(direction, step);
            // SAFETY: the synthesizer holds a live event source.
            let wheel = unsafe {
                sys::CGEventCreateScrollWheelEvent2(
                    self.source(),
                    sys::SCROLL_UNIT_LINE,
                    2,
                    vertical,
                    horizontal,
                    0,
                )
            };
            Self::post(gate, &Event::adopt(wheel)?)?;
        }
        Ok(())
    }

    fn source(&self) -> CGEventSourceRef {
        self.source.as_CFTypeRef().cast_mut()
    }

    fn mouse(&self, kind: u32, at: Point, button: u32) -> Result<Event, InputError> {
        let position = CGPoint { x: at.x, y: at.y };
        // SAFETY: the synthesizer holds a live event source.
        Event::adopt(unsafe { sys::CGEventCreateMouseEvent(self.source(), kind, position, button) })
    }

    fn key_event(&self, code: u16, down: bool) -> Result<Event, InputError> {
        // SAFETY: the synthesizer holds a live event source.
        Event::adopt(unsafe { sys::CGEventCreateKeyboardEvent(self.source(), code, down) })
    }

    /// Posts an event that presses or moves something, if the gate is open.
    fn post(gate: &Gate<'_>, event: &Event) -> Result<(), InputError> {
        if !gate.permits() {
            return Err(InputError::Cancelled);
        }
        Self::post_release(event);
        Ok(())
    }

    /// Posts an event without consulting the gate. Only for releasing what
    /// an earlier event pressed.
    fn post_release(event: &Event) {
        // SAFETY: `event` is a live event.
        unsafe { sys::CGEventPost(sys::HID_EVENT_TAP, event.raw()) }
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    /// A layout on which `a` and `q` have swapped places, `+` needs Shift
    /// on the main block and is unshifted on the keypad, and `1` is on both.
    fn french_like() -> Layout {
        let current = Tables::from_translation(|code, state| match (code, state) {
            (0x0C, 0 | COMMAND_KEY_STATE) => Some('a'),
            (0x00, 0 | COMMAND_KEY_STATE) => Some('q'),
            (0x08, 0 | COMMAND_KEY_STATE) => Some('c'),
            (0x18, 0) => Some('='),
            (0x18, SHIFT_KEY_STATE) | (0x45, 0) => Some('+'),
            (0x08, SHIFT_KEY_STATE) => Some('C'),
            (0x12, SHIFT_KEY_STATE) | (0x53, 0) => Some('1'),
            (0x24, _) => Some('\r'),
            (0x31, _) => Some(' '),
            _ => None,
        });
        Layout {
            current,
            ascii: Tables::default(),
        }
    }

    /// "Dvorak - QWERTY Command": Dvorak when typing, QWERTY with Command.
    fn dvorak_qwerty_command() -> Layout {
        let current = Tables::from_translation(|code, state| match (code, state) {
            (0x22, 0) => Some('c'),
            (0x22, COMMAND_KEY_STATE) => Some('i'),
            (0x08, 0) => Some('j'),
            (0x08, COMMAND_KEY_STATE) => Some('c'),
            (0x0D, 0) | (0x2B, COMMAND_KEY_STATE) => Some(','),
            (0x0D, COMMAND_KEY_STATE) | (0x2B, 0) => Some('w'),
            _ => None,
        });
        Layout {
            current,
            ascii: Tables::default(),
        }
    }

    /// Russian: Cyrillic letters plain, Latin ones only with Command, and a
    /// bracket that only the ASCII-capable layout has.
    fn russian() -> Layout {
        let current = Tables::from_translation(|code, state| match (code, state) {
            (0x08, 0) => Some('с'),
            (0x08, COMMAND_KEY_STATE) => Some('c'),
            _ => None,
        });
        let ascii = Tables::from_translation(|code, state| match (code, state) {
            (0x08, 0 | COMMAND_KEY_STATE) => Some('c'),
            (0x21, 0 | COMMAND_KEY_STATE) => Some('['),
            _ => None,
        });
        Layout { current, ascii }
    }

    const fn key_at(code: u16, shift: bool) -> Stroke {
        Stroke { code, shift }
    }

    #[test]
    fn a_character_is_typed_by_the_key_that_carries_it_on_this_layout() {
        let layout = french_like();
        let bare = Modifiers::NONE;
        assert_eq!(layout.stroke(Key::Char('a'), bare), Ok(key_at(0x0C, false)));
        assert_eq!(layout.stroke(Key::Char('q'), bare), Ok(key_at(0x00, false)));
        assert_eq!(layout.stroke(Key::Char('='), bare), Ok(key_at(0x18, false)));
    }

    #[test]
    fn a_character_on_the_main_block_and_the_keypad_is_pressed_on_the_main_block() {
        let layout = french_like();
        assert_eq!(
            layout.stroke(Key::Char('+'), Modifiers::COMMAND),
            Ok(key_at(0x18, true)),
            "shifted on the main block beats unshifted on the keypad"
        );
        assert_eq!(
            layout.stroke(Key::Char('1'), Modifiers::NONE),
            Ok(key_at(0x12, true))
        );
    }

    #[test]
    fn a_shortcut_uses_the_table_the_layout_has_for_command() {
        let layout = dvorak_qwerty_command();
        let copy = KeyChord::new(Modifiers::COMMAND, Key::Char('c'));
        assert_eq!(
            layout.stroke(copy.key, copy.modifiers),
            Ok(key_at(0x08, false)),
            "Command-C is the key that is C with Command held, not the one that types c"
        );
        assert_eq!(
            layout.stroke(Key::Char(','), Modifiers::COMMAND),
            Ok(key_at(0x2B, false))
        );
        assert_eq!(
            layout.stroke(Key::Char('c'), Modifiers::CONTROL),
            Ok(key_at(0x08, false)),
            "Control chords are shortcuts too"
        );
        assert_eq!(
            layout.stroke(Key::Char('c'), Modifiers::NONE),
            Ok(key_at(0x22, false)),
            "typing a character uses the plain table"
        );
        assert_eq!(
            layout.stroke(Key::Char('c'), Modifiers::OPTION),
            Ok(key_at(0x22, false))
        );
    }

    #[test]
    fn a_shortcut_on_a_layout_without_latin_letters_still_finds_its_key() {
        let layout = russian();
        assert_eq!(
            layout.stroke(Key::Char('c'), Modifiers::COMMAND),
            Ok(key_at(0x08, false))
        );
        assert_eq!(
            layout.stroke(Key::Char('['), Modifiers::COMMAND),
            Ok(key_at(0x21, false)),
            "last of all the ASCII-capable layout"
        );
        assert_eq!(
            layout.stroke(Key::Char('c'), Modifiers::NONE),
            Err(InputError::NoKeyFor('c')),
            "typing a Latin c on a Russian layout has no key"
        );
    }

    #[test]
    fn the_command_table_comes_before_the_plain_one_and_the_plain_one_before_ascii() {
        let current = Tables::from_translation(|code, state| match (code, state) {
            (0x01, COMMAND_KEY_STATE) | (0x02, 0) => Some('x'),
            (0x03, 0) => Some('y'),
            _ => None,
        });
        let ascii = Tables::from_translation(|code, state| match (code, state) {
            (0x04, 0 | COMMAND_KEY_STATE) => Some('x'),
            (0x05, 0 | COMMAND_KEY_STATE) => Some('y'),
            _ => None,
        });
        let layout = Layout { current, ascii };
        assert_eq!(
            layout.stroke(Key::Char('x'), Modifiers::COMMAND),
            Ok(key_at(0x01, false))
        );
        assert_eq!(
            layout.stroke(Key::Char('y'), Modifiers::COMMAND),
            Ok(key_at(0x03, false))
        );
    }

    #[test]
    fn a_character_the_layout_cannot_type_is_an_error_not_a_guess() {
        let layout = french_like();
        assert_eq!(
            layout.stroke(Key::Char('z'), Modifiers::COMMAND),
            Err(InputError::NoKeyFor('z'))
        );
        assert_eq!(
            Layout::default().stroke(Key::Char('a'), Modifiers::NONE),
            Err(InputError::NoKeyFor('a'))
        );
    }

    #[test]
    fn whitespace_and_control_characters_are_left_to_the_named_keys() {
        let layout = french_like();
        assert!(!layout.current.plain.contains_key(&' '));
        assert!(!layout.current.plain.contains_key(&'\r'));
    }

    #[test]
    fn every_named_key_has_a_fixed_code_on_any_layout() {
        let layout = Layout::default();
        let named = [
            (Key::Return, 0x24),
            (Key::Tab, 0x30),
            (Key::Space, 0x31),
            (Key::Delete, 0x33),
            (Key::Escape, 0x35),
            (Key::ForwardDelete, 0x75),
            (Key::Home, 0x73),
            (Key::End, 0x77),
            (Key::PageUp, 0x74),
            (Key::PageDown, 0x79),
            (Key::Left, 0x7B),
            (Key::Right, 0x7C),
            (Key::Down, 0x7D),
            (Key::Up, 0x7E),
            (Key::Function(1), 0x7A),
            (Key::Function(12), 0x6F),
            (Key::Function(20), 0x5A),
        ];
        for (key, code) in named {
            assert_eq!(
                layout.stroke(key, Modifiers::COMMAND),
                Ok(Stroke { code, shift: false }),
                "{key}"
            );
        }
        assert_eq!(
            layout.stroke(Key::Function(0), Modifiers::NONE),
            Err(InputError::NoSuchFunctionKey(0))
        );
        assert_eq!(
            layout.stroke(Key::Function(21), Modifiers::NONE),
            Err(InputError::NoSuchFunctionKey(21))
        );
    }

    #[test]
    fn the_layout_is_read_again_only_when_the_input_source_has_changed() {
        let mut reads = 0;
        let mut read = |source: &&str| {
            reads += 1;
            format!("layout of {source}")
        };
        let first = refreshed(None, "U.S.", &mut read);
        let same = refreshed(Some(first), "U.S.", &mut read);
        assert_eq!(same.layout, "layout of U.S.");
        let switched = refreshed(Some(same), "French", &mut read);
        assert_eq!(switched.layout, "layout of French");
        assert_eq!(reads, 2, "read once at first, once after the switch");
    }

    #[test]
    fn the_keyboard_layout_and_secure_input_are_refused_off_the_main_thread() {
        let refused = thread::spawn(|| {
            (
                MainThread::check().err(),
                Synthesizer::new().err(),
                secure_input_enabled().err(),
            )
        })
        .join()
        .unwrap();
        assert_eq!(
            refused,
            (
                Some(InputError::NotMainThread),
                Some(InputError::NotMainThread),
                Some(InputError::NotMainThread)
            )
        );
    }

    fn text(piece: &str) -> Piece {
        Piece::Text(piece.encode_utf16().collect())
    }

    #[test]
    fn text_is_split_into_events_of_at_most_twenty_units() {
        assert_eq!(pieces(""), []);
        assert_eq!(pieces("hello"), [text("hello")]);
        let twenty = "a".repeat(20);
        assert_eq!(pieces(&twenty), [text(&twenty)]);
        assert_eq!(
            pieces(&"a".repeat(45)),
            [text(&twenty), text(&twenty), text("aaaaa")]
        );
    }

    #[test]
    fn a_character_of_two_units_is_never_split_across_events() {
        // Nineteen letters leave one unit of room; the emoji needs two.
        let input = format!("{}😀b", "a".repeat(19));
        assert_eq!(pieces(&input), [text(&"a".repeat(19)), text("😀b")]);
        for piece in pieces(&"😀".repeat(25)) {
            let Piece::Text(units) = piece else {
                panic!("expected text")
            };
            assert!(units.len() <= MAX_TEXT_UNITS);
            assert!(
                String::from_utf16(&units).is_ok(),
                "a surrogate pair was split"
            );
        }
    }

    #[test]
    fn line_breaks_and_tabs_are_pressed_as_keys() {
        assert_eq!(
            pieces("a\nb\tc"),
            [
                text("a"),
                Piece::Key(Key::Return),
                text("b"),
                Piece::Key(Key::Tab),
                text("c"),
            ]
        );
        assert_eq!(
            pieces("a\r\nb"),
            [text("a"), Piece::Key(Key::Return), text("b")]
        );
        assert_eq!(pieces("\r"), [Piece::Key(Key::Return)]);
    }

    #[test]
    fn modifiers_become_event_flags() {
        assert_eq!(flags_of(Modifiers::NONE), 0);
        assert_eq!(flags_of(Modifiers::COMMAND), 0x0010_0000);
        assert_eq!(
            flags_of(
                Modifiers::COMMAND
                    .with(Modifiers::SHIFT)
                    .with(Modifiers::OPTION)
            ),
            0x0010_0000 | 0x0002_0000 | 0x0008_0000
        );
        assert_eq!(
            flags_of(Modifiers::CONTROL.with(Modifiers::FUNCTION)),
            0x0004_0000 | 0x0080_0000
        );
    }

    #[test]
    fn a_chord_keeps_the_bits_the_system_put_on_the_key() {
        // What the system sets on a new Left Arrow event: function key,
        // keypad, and the bit that marks an event as not coalesced.
        let arrow = 0x0080_0000 | 0x0020_0000 | 0x2000_0000;
        assert_eq!(
            merged_flags(arrow, event_flag::CONTROL),
            arrow | event_flag::CONTROL,
            "Control-Left must still look like the arrow key"
        );
        let letter = 0x2000_0000;
        assert_eq!(merged_flags(letter, 0), letter);
        assert_eq!(
            merged_flags(
                letter | event_flag::COMMAND | event_flag::ALPHA_SHIFT,
                event_flag::SHIFT
            ),
            letter | event_flag::SHIFT,
            "the chord alone decides the modifiers"
        );
    }

    #[test]
    fn scrolling_down_moves_the_view_toward_the_bottom() {
        assert_eq!(wheel_deltas(Direction::Down, 5), (-5, 0));
        assert_eq!(wheel_deltas(Direction::Up, 5), (5, 0));
        assert_eq!(wheel_deltas(Direction::Right, 3), (0, -3));
        assert_eq!(wheel_deltas(Direction::Left, 3), (0, 3));
    }

    #[test]
    fn a_long_scroll_is_posted_as_several_events_of_a_few_lines() {
        let steps = |lines| scroll_steps(lines).collect::<Vec<_>>();
        assert_eq!(steps(0), []);
        assert_eq!(steps(3), [3]);
        assert_eq!(steps(10), [10]);
        assert_eq!(steps(25), [10, 10, 5]);
        let long = steps(100_000);
        assert_eq!(long.len(), 10_000);
        assert!(long.iter().all(|&step| step == LINES_PER_EVENT));
        assert_eq!(
            scroll_steps(u32::MAX).map(u64::from).take(5).sum::<u64>(),
            50,
            "no step is ever larger than a few lines"
        );
    }

    #[test]
    fn nothing_is_posted_once_the_kill_switch_has_advanced() {
        let switch = KillSwitch::new();
        let stale = Gate::new(&switch, switch.current());
        switch.trip();
        assert!(!stale.permits());

        let mut synthesizer = Synthesizer::with_keyboard(Keyboard::Fixed(french_like())).unwrap();
        let chord = KeyChord::new(Modifiers::COMMAND, Key::Char('a'));
        assert_eq!(synthesizer.key(&stale, chord), Err(InputError::Cancelled));
        assert_eq!(
            synthesizer.type_text(&stale, "hello"),
            Err(InputError::Cancelled)
        );
        assert_eq!(
            synthesizer.scroll(&stale, None, Direction::Down, 3),
            Err(InputError::Cancelled)
        );
        assert_eq!(
            synthesizer.scroll(&stale, None, Direction::Down, 100_000),
            Err(InputError::Cancelled)
        );
        let origin = Point { x: 0.0, y: 0.0 };
        assert_eq!(
            synthesizer.click(&stale, origin, MouseButton::Left, ClickCount::Single),
            Err(InputError::Cancelled)
        );
    }

    #[test]
    fn a_chord_the_layout_cannot_type_fails_before_anything_is_posted() {
        let switch = KillSwitch::new();
        let open = Gate::new(&switch, switch.current());
        let mut synthesizer =
            Synthesizer::with_keyboard(Keyboard::Fixed(Layout::default())).unwrap();
        let chord = KeyChord::new(Modifiers::COMMAND, Key::Char('a'));
        assert_eq!(
            synthesizer.key(&open, chord),
            Err(InputError::NoKeyFor('a'))
        );
        assert_eq!(synthesizer.mapped_characters(), 0);
    }

    #[test]
    fn the_pointer_has_a_position() {
        let pointer = Synthesizer::pointer().unwrap();
        assert!(pointer.x.is_finite() && pointer.y.is_finite());
    }
}
