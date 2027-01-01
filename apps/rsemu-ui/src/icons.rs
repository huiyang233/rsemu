//! Crisp GPU vector SVG icons rendered directly through Rune's `Shape::fill_svg_with`.

use rune::shape::{FillRule, Shape};
use rune::{Color, El, canvas};

/// Renders a square SVG path icon at `size` logical points inside a `24x24` viewBox.
pub fn svg_icon(path_d: &'static str, size: f32, color: Color) -> El {
    let shape = Shape::new()
        .view_box(24.0, 24.0)
        .fill_svg_with(path_d, FillRule::EvenOdd, color);
    canvas(shape).size(size, size)
}

/// Green play triangle (`▶`).
pub fn play(size: f32, color: Color) -> El {
    svg_icon("M7 4.5L19.5 12L7 19.5Z", size, color)
}

/// Orange pause bars (`⏸`).
pub fn pause(size: f32, color: Color) -> El {
    svg_icon("M6 5H10V19H6ZM14 5H18V19H14Z", size, color)
}

/// Red stop square (`■`).
pub fn stop(size: f32, color: Color) -> El {
    svg_icon("M6 6H18V18H6Z", size, color)
}

/// Step-forward icon (`▶|`).
pub fn step(size: f32, color: Color) -> El {
    svg_icon("M5 5L14.5 12L5 19ZM16 5H19V19H16Z", size, color)
}

/// Left sidebar nav: SoC chip icon.
pub fn chip(size: f32, color: Color) -> El {
    svg_icon(
        "M7 7H17V17H7ZM9.5 9.5V14.5H14.5V9.5ZM9 2H11V5.5H9ZM13 2H15V5.5H13ZM9 18.5H11V22H9ZM13 18.5H15V22H13ZM2 9H5.5V11H2ZM2 13H5.5V15H2ZM18.5 9H22V11H18.5ZM18.5 13H22V15H18.5Z",
        size,
        color,
    )
}

/// Left sidebar nav: Board / peripherals icon.
pub fn board(size: f32, color: Color) -> El {
    svg_icon(
        "M3 5H21V19H3ZM5 7V17H19V7ZM7 9H12.5V13.5H7ZM14.5 9H17.5V11.2H14.5ZM14.5 13H17.5V15.2H14.5Z",
        size,
        color,
    )
}

/// Left sidebar nav: Wireless / Environment Wi-Fi waves icon.
pub fn wifi(size: f32, color: Color) -> El {
    svg_icon(
        "M12 18.2A1.8 1.8 0 1 1 12 21.8A1.8 1.8 0 1 1 12 18.2ZM12 13.5C14.1 13.5 16 14.3 17.4 15.6L16 17.1C14.9 16.1 13.5 15.5 12 15.5C10.5 15.5 9.1 16.1 8 17.1L6.6 15.6C8 14.3 9.9 13.5 12 13.5ZM12 8.8C15.5 8.8 18.6 10.2 20.9 12.4L19.5 13.9C17.6 12 14.9 10.8 12 10.8C9.1 10.8 6.4 12 4.5 13.9L3.1 12.4C5.4 10.2 8.5 8.8 12 8.8ZM12 4C16.8 4 21.1 5.9 24 9L22.5 10.4C19.9 7.7 16.2 6 12 6C7.8 6 4.1 7.7 1.5 10.4L0 9C2.9 5.9 7.2 4 12 4Z",
        size,
        color,
    )
}

/// Left sidebar nav: Debug bug icon.
pub fn debug(size: f32, color: Color) -> El {
    svg_icon(
        "M9.5 4H14.5V6.5H9.5ZM6.5 8H17.5V15.5C17.5 18.5 15.2 20.5 12 20.5C8.8 20.5 6.5 18.5 6.5 15.5ZM11 10.5V17.5H13V10.5ZM2.5 10H5.5V12H2.5ZM18.5 10H21.5V12H18.5ZM2.5 14.5H5.5V16.5H2.5ZM18.5 14.5H21.5V16.5H18.5Z",
        size,
        color,
    )
}

/// Left sidebar nav: Settings sliders icon (always crisp inside `0..24`).
pub fn settings(size: f32, color: Color) -> El {
    svg_icon(
        "M4 6H12V8H4ZM16 6H20V8H16ZM13 4.5H15V9.5H13ZM4 11H7V13H4ZM11 11H20V13H11ZM8 9.5H10V14.5H8ZM4 16H14V18H4ZM18 16H20V18H18ZM15 14.5H17V19.5H15Z",
        size,
        color,
    )
}

/// Panel chevron left (collapse left / expand right).
pub fn chevron_left(size: f32, color: Color) -> El {
    svg_icon(
        "M15.5 5L8.5 12L15.5 19L13.7 20.8L4.9 12L13.7 3.2Z",
        size,
        color,
    )
}

/// Panel chevron right (expand left / collapse right).
pub fn chevron_right(size: f32, color: Color) -> El {
    svg_icon(
        "M8.5 5L15.5 12L8.5 19L10.3 20.8L19.1 12L10.3 3.2Z",
        size,
        color,
    )
}
