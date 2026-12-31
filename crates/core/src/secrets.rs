//! Clave personal de Riot en el almacén de credenciales del sistema
//! (Credential Manager en Windows, Keychain en macOS, Secret Service
//! en Linux) mediante el crate `keyring`.
//!
//! Nunca se guarda en archivos de la app ni se escribe en el log. Si el
//! almacén del sistema falla, se avisa y la clave no se guarda en claro.

use crate::error::{CoreError, CoreResult};

const SERVICE: &str = "rift-companion";
const USER: &str = "riot-api-key";

fn entry() -> CoreResult<keyring::Entry> {
    keyring::Entry::new(SERVICE, USER).map_err(|e| {
        CoreError::msg(format!(
            "no se pudo acceder al almacén de credenciales del sistema: {e}. \
             La clave no se ha guardado en ningún archivo."
        ))
    })
}

pub fn store_riot_api_key(api_key: &str) -> CoreResult<()> {
    let key = api_key.trim();
    if key.is_empty() {
        return Err(CoreError::msg("la clave de Riot está vacía"));
    }
    entry()?.set_password(key).map_err(|e| {
        CoreError::msg(format!(
            "no se pudo guardar la clave en el almacén de credenciales del \
             sistema: {e}. No se ha guardado en claro en ningún archivo."
        ))
    })
}

/// `Ok(None)` si no hay clave guardada; error si el almacén falla.
pub fn load_riot_api_key() -> CoreResult<Option<String>> {
    match entry()?.get_password() {
        Ok(key) if !key.trim().is_empty() => Ok(Some(key)),
        Ok(_) => Ok(None),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(CoreError::msg(format!(
            "no se pudo leer la clave del almacén de credenciales del sistema: {e}"
        ))),
    }
}

pub fn delete_riot_api_key() -> CoreResult<()> {
    match entry()?.delete_credential() {
        Ok(()) => Ok(()),
        Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(CoreError::msg(format!(
            "no se pudo borrar la clave del almacén de credenciales: {e}"
        ))),
    }
}
