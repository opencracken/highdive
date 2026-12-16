//! The Apple C functions this crate calls.
//!
//! Each declaration is transcribed from the macOS SDK header named beside
//! it, and nothing outside this crate sees any of them: the modules next to
//! this one wrap them in safe interfaces.

use core::ffi::c_void;

use core_foundation_sys::{
    array::CFArrayRef,
    base::{Boolean, CFTypeID, CFTypeRef, OSStatus},
    mach_port::CFMachPortRef,
    string::CFStringRef,
};
use libc::pid_t;

/// `AXUIElementRef`, from `AXUIElement.h`.
pub(crate) type AXUIElementRef = *const c_void;
/// `AXValueRef`, from `AXValue.h`.
pub(crate) type AXValueRef = *const c_void;
/// `AXError`, from `AXError.h`: a signed 32-bit code.
pub(crate) type AXError = i32;
/// `CGEventRef`, from `CGEventTypes.h`.
pub(crate) type CGEventRef = *mut c_void;
/// `CGEventSourceRef`, from `CGEventTypes.h`.
pub(crate) type CGEventSourceRef = *mut c_void;
/// `TISInputSourceRef`, from `TextInputSources.h`.
pub(crate) type TISInputSourceRef = *mut c_void;
/// `CGDirectDisplayID`, from `CGDirectDisplay.h`.
pub(crate) type CGDirectDisplayID = u32;
/// `CGError`, from `CGError.h`: a signed 32-bit code.
pub(crate) type CGError = i32;

/// `CGPoint`, from `CGGeometry.h`. `CGFloat` is a double on every 64-bit Mac.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct CGPoint {
    pub(crate) x: f64,
    pub(crate) y: f64,
}

/// `CGSize`, from `CGGeometry.h`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct CGSize {
    pub(crate) width: f64,
    pub(crate) height: f64,
}

/// `CGRect`, from `CGGeometry.h`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct CGRect {
    pub(crate) origin: CGPoint,
    pub(crate) size: CGSize,
}

/// `CGEventTapCallBack`, from `CGEventTypes.h`.
pub(crate) type CGEventTapCallBack = unsafe extern "C" fn(
    proxy: *mut c_void,
    kind: u32,
    event: CGEventRef,
    user_info: *mut c_void,
) -> CGEventRef;

/// Values of `AXError`.
pub(crate) mod ax_error {
    use super::AXError;

    pub(crate) const SUCCESS: AXError = 0;
    pub(crate) const INVALID_ELEMENT: AXError = -25_202;
    pub(crate) const CANNOT_COMPLETE: AXError = -25_204;
    pub(crate) const ATTRIBUTE_UNSUPPORTED: AXError = -25_205;
    pub(crate) const ACTION_UNSUPPORTED: AXError = -25_206;
    pub(crate) const API_DISABLED: AXError = -25_211;
    pub(crate) const NO_VALUE: AXError = -25_212;
}

/// Values of `AXValueType`, from `AXValue.h`.
pub(crate) mod ax_value {
    pub(crate) const POINT: u32 = 1;
    pub(crate) const SIZE: u32 = 2;
    pub(crate) const ERROR: u32 = 5;
}

/// Values of `CGEventType`, from `CGEventTypes.h` and `IOLLEvent.h`.
pub(crate) mod event_type {
    pub(crate) const LEFT_MOUSE_DOWN: u32 = 1;
    pub(crate) const LEFT_MOUSE_UP: u32 = 2;
    pub(crate) const RIGHT_MOUSE_DOWN: u32 = 3;
    pub(crate) const RIGHT_MOUSE_UP: u32 = 4;
    pub(crate) const MOUSE_MOVED: u32 = 5;
    pub(crate) const LEFT_MOUSE_DRAGGED: u32 = 6;
    pub(crate) const RIGHT_MOUSE_DRAGGED: u32 = 7;
    pub(crate) const KEY_DOWN: u32 = 10;
    pub(crate) const FLAGS_CHANGED: u32 = 12;
    pub(crate) const SCROLL_WHEEL: u32 = 22;
    pub(crate) const OTHER_MOUSE_DOWN: u32 = 25;
    pub(crate) const OTHER_MOUSE_UP: u32 = 26;
    pub(crate) const OTHER_MOUSE_DRAGGED: u32 = 27;
    pub(crate) const TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
    pub(crate) const TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;
}

/// Values of `CGEventField`, from `CGEventTypes.h`.
pub(crate) mod event_field {
    pub(crate) const MOUSE_CLICK_STATE: u32 = 1;
    pub(crate) const KEYBOARD_AUTOREPEAT: u32 = 8;
    pub(crate) const KEYBOARD_KEYCODE: u32 = 9;
    pub(crate) const SOURCE_USER_DATA: u32 = 42;
}

/// Values of `CGEventFlags`, from `CGEventTypes.h` and `IOLLEvent.h`.
pub(crate) mod event_flag {
    pub(crate) const ALPHA_SHIFT: u64 = 0x0001_0000;
    pub(crate) const SHIFT: u64 = 0x0002_0000;
    pub(crate) const CONTROL: u64 = 0x0004_0000;
    pub(crate) const ALTERNATE: u64 = 0x0008_0000;
    pub(crate) const COMMAND: u64 = 0x0010_0000;
    pub(crate) const SECONDARY_FN: u64 = 0x0080_0000;
}

/// `kCGHIDEventTap`, a `CGEventTapLocation`.
pub(crate) const HID_EVENT_TAP: u32 = 0;
/// `kCGSessionEventTap`, a `CGEventTapLocation`.
pub(crate) const SESSION_EVENT_TAP: u32 = 1;
/// `kCGHeadInsertEventTap`, a `CGEventTapPlacement`.
pub(crate) const HEAD_INSERT_EVENT_TAP: u32 = 0;
/// `kCGEventTapOptionListenOnly`, a `CGEventTapOptions`.
pub(crate) const TAP_OPTION_LISTEN_ONLY: u32 = 1;
/// `kCGEventSourceStatePrivate`, a `CGEventSourceStateID`.
pub(crate) const EVENT_SOURCE_STATE_PRIVATE: i32 = -1;
/// `kCGScrollEventUnitLine`, a `CGScrollEventUnit`.
pub(crate) const SCROLL_UNIT_LINE: u32 = 1;
/// `kCGMouseButtonLeft`, `kCGMouseButtonRight` and `kCGMouseButtonCenter`.
pub(crate) const MOUSE_BUTTON_LEFT: u32 = 0;
pub(crate) const MOUSE_BUTTON_RIGHT: u32 = 1;
pub(crate) const MOUSE_BUTTON_CENTER: u32 = 2;
/// `kCGErrorSuccess`, a `CGError`.
pub(crate) const CG_ERROR_SUCCESS: CGError = 0;
/// `kUCKeyActionDisplay`, from `UnicodeUtilities.h`.
pub(crate) const KEY_ACTION_DISPLAY: u16 = 3;
/// `kUCKeyTranslateNoDeadKeysMask`, from `UnicodeUtilities.h`.
pub(crate) const KEY_TRANSLATE_NO_DEAD_KEYS: u32 = 1;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    // AXUIElement.h
    pub(crate) safe fn AXIsProcessTrusted() -> Boolean;
    pub(crate) safe fn AXUIElementGetTypeID() -> CFTypeID;
    pub(crate) safe fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    pub(crate) safe fn AXUIElementCreateApplication(pid: pid_t) -> AXUIElementRef;
    pub(crate) fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> AXError;
    pub(crate) fn AXUIElementCopyMultipleAttributeValues(
        element: AXUIElementRef,
        attributes: CFArrayRef,
        options: u32,
        values: *mut CFArrayRef,
    ) -> AXError;
    pub(crate) fn AXUIElementSetAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: CFTypeRef,
    ) -> AXError;
    pub(crate) fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef)
    -> AXError;
    pub(crate) fn AXUIElementSetMessagingTimeout(element: AXUIElementRef, seconds: f32) -> AXError;
    pub(crate) fn AXUIElementGetPid(element: AXUIElementRef, pid: *mut pid_t) -> AXError;

    // AXValue.h
    pub(crate) safe fn AXValueGetTypeID() -> CFTypeID;
    pub(crate) fn AXValueGetType(value: AXValueRef) -> u32;
    pub(crate) fn AXValueGetValue(value: AXValueRef, kind: u32, out: *mut c_void) -> Boolean;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    // CGEvent.h
    pub(crate) safe fn CGPreflightListenEventAccess() -> bool;
    pub(crate) safe fn CGPreflightPostEventAccess() -> bool;
    pub(crate) fn CGEventCreate(source: CGEventSourceRef) -> CGEventRef;
    pub(crate) fn CGEventCreateMouseEvent(
        source: CGEventSourceRef,
        kind: u32,
        position: CGPoint,
        button: u32,
    ) -> CGEventRef;
    pub(crate) fn CGEventCreateKeyboardEvent(
        source: CGEventSourceRef,
        key_code: u16,
        key_down: bool,
    ) -> CGEventRef;
    pub(crate) fn CGEventCreateScrollWheelEvent2(
        source: CGEventSourceRef,
        units: u32,
        wheel_count: u32,
        wheel1: i32,
        wheel2: i32,
        wheel3: i32,
    ) -> CGEventRef;
    pub(crate) fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    pub(crate) fn CGEventGetFlags(event: CGEventRef) -> u64;
    pub(crate) fn CGEventSetFlags(event: CGEventRef, flags: u64);
    pub(crate) fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    pub(crate) fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    pub(crate) fn CGEventKeyboardSetUnicodeString(
        event: CGEventRef,
        length: libc::c_ulong,
        string: *const u16,
    );
    pub(crate) fn CGEventPost(tap: u32, event: CGEventRef);
    pub(crate) fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: u64,
        callback: CGEventTapCallBack,
        user_info: *mut c_void,
    ) -> CFMachPortRef;
    pub(crate) fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
    pub(crate) fn CGEventTapIsEnabled(tap: CFMachPortRef) -> bool;

    // CGEventSource.h
    pub(crate) fn CGEventSourceCreate(state: i32) -> CGEventSourceRef;
    pub(crate) fn CGEventSourceSetUserData(source: CGEventSourceRef, user_data: i64);
    pub(crate) fn CGEventSourceSetLocalEventsSuppressionInterval(
        source: CGEventSourceRef,
        seconds: f64,
    );

    // CGDirectDisplay.h
    pub(crate) fn CGGetActiveDisplayList(
        max_displays: u32,
        active_displays: *mut CGDirectDisplayID,
        display_count: *mut u32,
    ) -> CGError;
    pub(crate) safe fn CGDisplayBounds(display: CGDirectDisplayID) -> CGRect;

    // CGWindow.h
    pub(crate) safe fn CGPreflightScreenCaptureAccess() -> bool;
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    // TextInputSources.h
    pub(crate) fn TISCopyCurrentKeyboardLayoutInputSource() -> TISInputSourceRef;
    pub(crate) fn TISCopyCurrentASCIICapableKeyboardLayoutInputSource() -> TISInputSourceRef;
    pub(crate) fn TISGetInputSourceProperty(
        source: TISInputSourceRef,
        key: CFStringRef,
    ) -> *mut c_void;
    #[link_name = "kTISPropertyUnicodeKeyLayoutData"]
    pub(crate) static TIS_PROPERTY_UNICODE_KEY_LAYOUT_DATA: CFStringRef;

    // Events.h
    pub(crate) fn LMGetKbdType() -> u8;

    // CarbonEventsCore.h
    pub(crate) fn IsSecureEventInputEnabled() -> Boolean;
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    // UnicodeUtilities.h
    pub(crate) fn UCKeyTranslate(
        layout: *const c_void,
        virtual_key_code: u16,
        key_action: u16,
        modifier_key_state: u32,
        keyboard_type: u32,
        options: u32,
        dead_key_state: *mut u32,
        max_length: libc::c_ulong,
        actual_length: *mut libc::c_ulong,
        string: *mut u16,
    ) -> OSStatus;
}
