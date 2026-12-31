use crate::cache::RecommendationCache;
use crate::datadragon::DataDragon;
use crate::error::{CoreError, CoreResult};
use crate::model::{ChampionRef, RankedMode, Recommendation, Role};
use crate::opgg::OpggClient;
use crate::preset::{find_preset, Preset};
use std::future::Future;
use std::sync::Arc;
use tokio::sync::Mutex;

/// Fuente de recomendaciones. Hoy: OP.GG + caché + presets.
/// Mañana el colector con la API de Riot implementará este mismo trait
/// y podrá mandar sobre OP.GG cuando su muestra local sea suficiente,
/// sin tocar la interfaz ni la integración con el cliente.
pub trait RecommendationProvider: Send + Sync {
    fn recommendation(
        &self,
        champion: &ChampionRef,
        role: Role,
        mode: RankedMode,
    ) -> impl Future<Output = CoreResult<Recommendation>> + Send;
}

pub struct CompositeProvider {
    opgg: Mutex<OpggClient>,
    cache: RecommendationCache,
    presets: Vec<Preset>,
    dd: Arc<DataDragon>,
}

impl CompositeProvider {
    pub fn new(
        cache: RecommendationCache,
        presets: Vec<Preset>,
        dd: Arc<DataDragon>,
    ) -> CoreResult<Self> {
        Ok(Self {
            opgg: Mutex::new(OpggClient::new()?),
            cache,
            presets,
            dd,
        })
    }
}

impl RecommendationProvider for CompositeProvider {
    async fn recommendation(
        &self,
        champion: &ChampionRef,
        role: Role,
        mode: RankedMode,
    ) -> CoreResult<Recommendation> {
        if let Some(cached) = self.cache.get_fresh(champion.id, role, mode) {
            if self.dd.validate(&cached).is_ok() {
                return Ok(cached);
            }
        }

        let live = {
            let mut client = self.opgg.lock().await;
            client
                .champion_analysis(champion, role, mode, &self.dd)
                .await
        };

        match live {
            Ok(rec) => {
                let _ = self.cache.put(&rec);
                Ok(rec)
            }
            Err(live_error) => {
                if let Some(stale) = self.cache.get_any(champion.id, role, mode) {
                    if self.dd.validate(&stale).is_ok() {
                        return Ok(stale);
                    }
                }
                if let Some(mut preset) = find_preset(&self.presets, champion.id, role) {
                    preset.mode = mode;
                    self.dd.validate(&preset)?;
                    return Ok(preset);
                }
                Err(CoreError::msg(format!(
                    "sin recomendación para {}: {live_error}. \
                     Añade un preset en presets.json como reserva.",
                    champion.name
                )))
            }
        }
    }
}
