//! Screen geometry in global coordinates.

use serde::{Deserialize, Serialize};

/// A position in global screen coordinates, in points.
///
/// The origin is the top-left corner of the main display and `y` grows
/// downward, matching the coordinates the operating system uses for input
/// events.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    /// Horizontal position.
    pub x: f64,
    /// Vertical position.
    pub y: f64,
}

/// An axis-aligned rectangle in global screen coordinates, in points.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Extent to the right of `x`.
    pub width: f64,
    /// Extent below `y`.
    pub height: f64,
}

impl Rect {
    /// The midpoint, which is where a pointer click on this rectangle lands.
    #[must_use]
    pub fn center(self) -> Point {
        Point {
            x: self.x + self.width / 2.0,
            y: self.y + self.height / 2.0,
        }
    }

    /// Whether the rectangle covers no area. A rectangle with a `NaN` side is empty.
    #[must_use]
    pub fn is_empty(self) -> bool {
        let has_area = self.width > 0.0 && self.height > 0.0;
        !has_area
    }

    /// Whether the two rectangles share any area.
    #[must_use]
    pub fn intersects(self, other: Self) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && self.x < other.x + other.width
            && other.x < self.x + self.width
            && self.y < other.y + other.height
            && other.y < self.y + self.height
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn center_is_the_midpoint() {
        assert_eq!(
            rect(10.0, 20.0, 100.0, 40.0).center(),
            Point { x: 60.0, y: 40.0 }
        );
    }

    #[test]
    fn degenerate_rectangles_are_empty() {
        assert!(rect(0.0, 0.0, 0.0, 10.0).is_empty());
        assert!(rect(0.0, 0.0, 10.0, -1.0).is_empty());
        assert!(rect(0.0, 0.0, f64::NAN, 10.0).is_empty());
        assert!(!rect(0.0, 0.0, 1.0, 1.0).is_empty());
    }

    #[test]
    fn intersection_requires_shared_area() {
        let window = rect(0.0, 0.0, 100.0, 100.0);
        assert!(window.intersects(rect(50.0, 50.0, 100.0, 100.0)));
        assert!(
            !window.intersects(rect(100.0, 0.0, 10.0, 10.0)),
            "touching edges do not overlap"
        );
        assert!(!window.intersects(rect(0.0, 500.0, 10.0, 10.0)));
        assert!(!window.intersects(rect(10.0, 10.0, 0.0, 0.0)));
    }
}
