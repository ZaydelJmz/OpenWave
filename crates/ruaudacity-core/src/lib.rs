#![allow(
    clippy::ptr_arg,
    clippy::needless_range_loop,
    clippy::too_many_arguments,
    clippy::inconsistent_digit_grouping
)]

//! ruAudacity core: audio model, DSP, effects, editing, file IO, and the
//! native project format. Independent implementation, no Audacity code.

pub mod advanced;
pub mod changelog_features;
pub mod compat;
pub mod dsp;
pub mod dsp_extra;
pub mod edit;
pub mod effects;
pub mod effects2;
pub mod encode;
pub mod generate;
pub mod historical_features;
pub mod io;
pub mod metadata;
pub mod midi;
pub mod mix;
pub mod model;
pub mod nyquist;
pub mod peaks;
pub mod project;
pub mod quick_fix;
pub mod spectral;

pub use effects::{apply_effect, Effect};
pub use model::{FrameRange, Marker, Project, Track};
pub use project::{demo_project, load_project, save_project};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
