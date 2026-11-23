//! Tuisee (`tuisee`): terminal UI vision for agents. Turns a terminal pane or screenshot into numbered,
//! addressable objects on a lettered grid, as text and as an overlay image.

pub mod act_at;
pub mod delta;
pub mod steer;
pub mod guard;
pub mod eye;
pub mod boxchars;
pub mod features;
pub mod frames;
pub mod grid;
pub mod interact;
pub mod look;
pub mod mcp;
pub mod render;
pub mod sandbox;
pub mod screen;
pub mod shapes;
pub mod watch;
pub mod zellij;

pub mod stream;
mod tui_test;
mod vision_stream;
mod stream_sessions;
