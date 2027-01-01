//! Credenciales en el almacén del sistema (Credential Manager en
//! Windows, Keychain en macOS, Secret Service en Linux) mediante el
//! crate `keyring`: la clave personal de Riot y la bot password de
//! Fandom para Leaguepedia.
//!
//! Nunca se guardan en archivos de la app ni se escriben en el log.
//! Si el almacén del sistema falla, se avisa y no se guarda en claro.

use crate::error::{CoreError, CoreResult};

const SERVICE: &str = "rift-companion";
const RIOT_USER: &str = "riot-api-key";
const FANDOM_USER: &str = "fandom-bot-password";

fn entry(user: &str) -> CoreResult<keyring::Entry> {
    keyring::Entry::new(SERVICE, user).map_err(|e| {
        CoreError::msg(format!(
            "no se pudo acceder al almacén de credenciales del sistema: {e}. \
             La credencial no se ha guardado en ningún archivo."
        ))
    })
}

fn store(user: &str, secret: &str, what: &str) -> CoreResult<()> {
    let secret = secret.trim();
    if secret.is_empty() {
        return Err(CoreError::msg(format!("{what} está vacía")));
    }
    entry(user)?.set_password(secret).map_err(|e| {
        CoreError::msg(format!(
            "no se pudo guardar {what} en el almacén de credenciales del \
             sistema: {e}. No se ha guardado en claro en ningún archivo."
        ))
    })
}

/// `Ok(None)` si no hay credencial guardada; error si el almacén falla.
fn load(user: &str, what: &str) -> CoreResult<Option<String>> {
    match entry(user)?.get_password() {
        Ok(secret) if !secret.trim().is_empty() => Ok(Some(secret)),
        Ok(_) => Ok(None),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(CoreError::msg(format!(
            "no se pudo leer {what} del almacén de credenciales del sistema: {e}"
        ))),
    }
}

fn delete(user: &str, what: &str) -> CoreResult<()> {
    match entry(user)?.delete_credential() {
        Ok(()) => Ok(()),
        Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(CoreError::msg(format!(
            "no se pudo borrar {what} del almacén de credenciales: {e}"
        ))),
    }
}

pub fn store_riot_api_key(api_key: &str) -> CoreResult<()> {
    store(RIOT_USER, api_key, "la clave de Riot")
}

pub fn load_riot_api_key() -> CoreResult<Option<String>> {
    load(RIOT_USER, "la clave de Riot")
}

pub fn delete_riot_api_key() -> CoreResult<()> {
    delete(RIOT_USER, "la clave de Riot")
}

pub fn store_fandom_bot_password(password: &str) -> CoreResult<()> {
    store(FANDOM_USER, password, "la bot password de Fandom")
}

pub fn load_fandom_bot_password() -> CoreResult<Option<String>> {
    load(FANDOM_USER, "la bot password de Fandom")
}

pub fn delete_fandom_bot_password() -> CoreResult<()> {
    delete(FANDOM_USER, "la bot password de Fandom")
}
