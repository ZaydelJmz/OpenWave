//! ruAudacity core: audio model, DSP, effects, editing, file IO, and the
//! native project format. Independent implementation, no Audacity code.

pub mod dsp;
pub mod dsp_extra;
pub mod edit;
pub mod effects;
pub mod generate;
pub mod io;
pub mod mix;
pub mod model;
pub mod peaks;
pub mod project;

pub use effects::{apply_effect, Effect};
pub use model::{FrameRange, Marker, Project, Track};
pub use project::{demo_project, load_project, save_project};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
