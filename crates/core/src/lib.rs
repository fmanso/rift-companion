//! Núcleo de Rift Companion, sin interfaz: integración con el cliente
//! de League (LCU), Data Dragon, proveedor OP.GG vía MCP, caché y presets.
//! Todo lo de aquí es testeable sin UI y sin el cliente abierto.

pub mod cache;
pub mod datadragon;
pub mod diag;
pub mod error;
pub mod lcu;
pub mod lockfile;
pub mod model;
pub mod opgg;
pub mod preset;
pub mod provider;

pub use error::{CoreError, CoreResult};
pub use model::{
    ChampSelectState, QueueInfo, RankedGate, RankedMode, Recommendation, RecommendationSource, Role,
};
