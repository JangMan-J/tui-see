//! `tui-trial watch`: the engine that turns a stream of terminal frames into deliveries, with six slots
//! filled by external entrants (docs/entrant-spec.md).

pub mod combo;
pub mod engine;
pub mod gauntlet;
pub mod entrant;
pub mod null;
pub mod presets;
pub mod replay;
pub mod score;
pub mod live;
