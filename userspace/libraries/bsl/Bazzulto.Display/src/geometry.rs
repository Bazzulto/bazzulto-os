//! Geometry: points, sizes and rectangles in pixels.
//!
//! Edges are computed in 64-bit and clamped to `i32`, so no method
//! overflows.

/// A point; `y` grows downwards. Stability: stable.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Point {
    /// Horizontal coordinate.
    pub x: i32,
    /// Vertical coordinate.
    pub y: i32,
}

impl Point {
    /// A point at `(x, y)`. Stability: stable.
    pub const fn new(x: i32, y: i32) -> Point {
        Point { x, y }
    }

    /// The origin `(0, 0)`. Stability: stable.
    pub const ZERO: Point = Point { x: 0, y: 0 };
}

/// A width and height. Stability: stable.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Size {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl Size {
    /// A size of `width` x `height`. Stability: stable.
    pub const fn new(width: u32, height: u32) -> Size {
        Size { width, height }
    }

    /// Number of pixels. Stability: stable.
    pub fn area(self) -> u64 {
        self.width as u64 * self.height as u64
    }

    /// Whether either dimension is zero. Stability: stable.
    pub fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }
}

/// An axis-aligned rectangle; `origin` is the top-left corner, the right and
/// bottom edges are exclusive. Stability: stable.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Rect {
    /// Top-left corner.
    pub origin: Point,
    /// Dimensions.
    pub size: Size,
}

fn clamp_to_i32(value: i64) -> i32 {
    value.clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

impl Rect {
    /// A rectangle at `(x, y)` of `width` x `height`. Stability: stable.
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Rect {
        Rect { origin: Point { x, y }, size: Size { width, height } }
    }

    /// Left edge. Stability: stable.
    pub fn x(self) -> i32 { self.origin.x }
    /// Top edge. Stability: stable.
    pub fn y(self) -> i32 { self.origin.y }
    /// Width. Stability: stable.
    pub fn width(self) -> u32 { self.size.width }
    /// Height. Stability: stable.
    pub fn height(self) -> u32 { self.size.height }

    /// Right edge (exclusive), clamped to `i32::MAX`. Stability: stable.
    pub fn right(self) -> i32 {
        clamp_to_i32(self.origin.x as i64 + self.size.width as i64)
    }

    /// Bottom edge (exclusive), clamped to `i32::MAX`. Stability: stable.
    pub fn bottom(self) -> i32 {
        clamp_to_i32(self.origin.y as i64 + self.size.height as i64)
    }

    /// Whether `point` lies inside. Stability: stable.
    pub fn contains(self, point: Point) -> bool {
        point.x >= self.x() && point.x < self.right() && point.y >= self.y() && point.y < self.bottom()
    }

    /// The overlap of two rectangles, or `None` if they do not overlap.
    ///
    /// Stability: stable.
    pub fn intersection(self, other: Rect) -> Option<Rect> {
        let left = self.x().max(other.x());
        let top = self.y().max(other.y());
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        (right > left && bottom > top)
            .then(|| Rect::new(left, top, (right as i64 - left as i64) as u32, (bottom as i64 - top as i64) as u32))
    }

    /// Whether the rectangle has no area. Stability: stable.
    pub fn is_empty(self) -> bool {
        self.size.is_empty()
    }
}
