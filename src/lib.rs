//! Tuisee (`tuisee`): terminal UI vision for agents. Turns a terminal grid or screenshot into numbered,
//! addressable objects on a lettered grid, as text and as an overlay image.

pub mod eye;
pub mod act_at;
pub mod steer;
pub mod guard;
pub mod delta;
pub mod boxchars;
pub mod features;
pub mod frames;
pub mod grid;
pub mod look;
pub mod mcp;
pub mod render;
pub mod screen;
pub mod shapes;
pub mod watch;

pub mod stream;
mod ansi_capture;
mod desktop_capture;
mod tui_test;
mod vision_stream;
mod stream_sessions;

pub mod region;
