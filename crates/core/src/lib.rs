//! Núcleo de Rift Companion, sin interfaz: integración con el cliente
//! de League (LCU), Data Dragon, proveedor OP.GG vía MCP, API oficial
//! de Riot, colector local con SQLite, caché, presets y ajustes.
//! Todo lo de aquí es testeable sin UI y sin el cliente abierto.

#![recursion_limit = "256"]

pub mod backup;
pub mod cache;
pub mod coachless;
pub mod collector;
pub mod components;
pub mod coverage;
pub mod datadragon;
pub mod diag;
pub mod diagnostics;
pub mod draft;
pub mod error;
pub mod lcu;
pub mod leaguepedia;
pub mod learning;
pub mod lockfile;
pub mod matchup;
pub mod meta;
pub mod model;
pub mod opgg;
pub mod patchnotes;
pub mod postgame;
pub mod preset;
pub mod provider;
pub mod ratelimit;
pub mod riot;
pub mod secrets;
pub mod session;
pub mod settings;
pub mod store;
pub mod update;
pub mod variants;
pub mod zipfile;

pub use error::{CoreError, CoreResult};
pub use model::{
    ChampSelectState, QueueInfo, RankedGate, RankedMode, Recommendation, RecommendationSource, Role,
};
