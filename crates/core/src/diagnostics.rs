//! Informe de diagnóstico para compartir y saneado de secretos.
//!
//! [`sanitize`] redacta lo que nunca debe salir en un log ni en un
//! informe: claves de Riot (`RGAPI-…`), valores tras claves tipo
//! `password=`/`api-key:`/`token:` y la contraseña de un lockfile
//! del cliente si apareciera pegada en un texto. Sin regex: escaneo
//! manual, pensado para pecar de más (redactar de sobra) antes que
//! dejar pasar un secreto. `DiagLog::log` lo aplica siempre y el
//! informe lo reaplica a todo, incluido el log antiguo.

use std::path::Path;

/// Texto que sustituye a cada secreto redactado.
pub const REDACTED: &str = "[redactado]";

/// Claves cuyo valor (tras `=` o `:`) se redacta. De más larga a más
/// corta para que `bot-password` gane a `password` en la misma
/// posición. La comparación ignora mayúsculas.
const SECRET_KEYS: &[&str] = &[
    "bot-password",
    "bot_password",
    "lockfile-password",
    "lockfile_password",
    "riot-api-key",
    "riot_api_key",
    "api-key",
    "api_key",
    "apikey",
    "access-token",
    "access_token",
    "auth-token",
    "auth_token",
    "secret-key",
    "secret_key",
    "authorization",
    "password",
    "passwd",
    "secret",
    "token",
];

fn is_value_delimiter(byte: u8) -> bool {
    byte.is_ascii_whitespace()
        || matches!(
            byte,
            b',' | b';' | b'&' | b']' | b'}' | b')' | b'>' | b'<' | b'"' | b'\''
        )
}

/// Si en `bytes[start..]` empieza una clave secreta seguida de `=` o
/// `:` (con espacios y comillas opcionales, como en JSON), devuelve
/// el rango del valor a redactar.
fn secret_value_range(bytes: &[u8], start: usize) -> Option<(usize, usize)> {
    for key in SECRET_KEYS {
        let key_bytes = key.as_bytes();
        if start + key_bytes.len() > bytes.len()
            || !bytes[start..start + key_bytes.len()].eq_ignore_ascii_case(key_bytes)
        {
            continue;
        }
        let mut pos = start + key_bytes.len();
        // La clave no puede seguir con más letras: `tokenizer:` o
        // `secretos:` no son claves. Sí puede cerrar comilla (JSON).
        if pos < bytes.len()
            && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_' || bytes[pos] == b'-')
        {
            continue;
        }
        if pos < bytes.len() && (bytes[pos] == b'"' || bytes[pos] == b'\'') {
            pos += 1;
        }
        while pos < bytes.len() && (bytes[pos] == b' ' || bytes[pos] == b'\t') {
            pos += 1;
        }
        if pos >= bytes.len() || (bytes[pos] != b'=' && bytes[pos] != b':') {
            continue;
        }
        pos += 1;
        while pos < bytes.len() && (bytes[pos] == b' ' || bytes[pos] == b'\t') {
            pos += 1;
        }
        // Ya redactado: idempotente, no se vuelve a tocar.
        if bytes[pos..].starts_with(REDACTED.as_bytes()) {
            return None;
        }
        // Valor entre comillas: hasta la comilla de cierre.
        if pos < bytes.len() && (bytes[pos] == b'"' || bytes[pos] == b'\'') {
            let quote = bytes[pos];
            let value_start = pos + 1;
            let mut end = value_start;
            while end < bytes.len() && bytes[end] != quote && bytes[end] != b'\n' {
                end += 1;
            }
            if end > value_start {
                return Some((value_start, end));
            }
            return None;
        }
        let value_start = pos;
        let mut end = pos;
        while end < bytes.len() && !is_value_delimiter(bytes[end]) {
            end += 1;
        }
        // `Authorization: Bearer <token>`: el secreto es el token,
        // no la palabra Bearer; se redacta el conjunto.
        if bytes[value_start..end].eq_ignore_ascii_case(b"bearer")
            || bytes[value_start..end].eq_ignore_ascii_case(b"basic")
        {
            let mut token_start = end;
            while token_start < bytes.len()
                && (bytes[token_start] == b' ' || bytes[token_start] == b'\t')
            {
                token_start += 1;
            }
            let mut token_end = token_start;
            while token_end < bytes.len() && !is_value_delimiter(bytes[token_end]) {
                token_end += 1;
            }
            if token_end > token_start {
                end = token_end;
            }
        }
        // Un valor que ya es la redacción no se toca (idempotente).
        if end > value_start && &bytes[value_start..end] != REDACTED.as_bytes() {
            return Some((value_start, end));
        }
        return None;
    }
    None
}

/// Si en `start` empieza `RGAPI-` seguido de la clave, devuelve el
/// fin de la clave completa.
fn rgapi_range(bytes: &[u8], start: usize) -> Option<usize> {
    const PREFIX: &[u8] = b"RGAPI-";
    if start + PREFIX.len() > bytes.len()
        || !bytes[start..start + PREFIX.len()].eq_ignore_ascii_case(PREFIX)
    {
        return None;
    }
    let mut end = start + PREFIX.len();
    while end < bytes.len()
        && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'-' || bytes[end] == b'_')
    {
        end += 1;
    }
    // Sin cuerpo no hay clave que redactar (`RGAPI-` a secas).
    (end > start + PREFIX.len()).then_some(end)
}

/// Si en `start` empieza un `Bearer <token>`, devuelve el rango del
/// token.
fn bearer_range(bytes: &[u8], start: usize) -> Option<(usize, usize)> {
    const WORD: &[u8] = b"bearer";
    if start + WORD.len() > bytes.len()
        || !bytes[start..start + WORD.len()].eq_ignore_ascii_case(WORD)
    {
        return None;
    }
    let mut pos = start + WORD.len();
    if pos >= bytes.len() || !bytes[pos].is_ascii_whitespace() {
        return None;
    }
    while pos < bytes.len() && (bytes[pos] == b' ' || bytes[pos] == b'\t') {
        pos += 1;
    }
    let value_start = pos;
    while pos < bytes.len() && !is_value_delimiter(bytes[pos]) {
        pos += 1;
    }
    (pos > value_start).then_some((value_start, pos))
}

/// Redacta la contraseña de un lockfile pegado tal cual
/// (`LeagueClient:<pid>:<puerto>:<contraseña>:https`) buscando el
/// sufijo `:https`/`:http` y caminando hacia atrás por los campos.
fn sanitize_lockfiles(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut pos = 0;
    while pos < bytes.len() {
        let suffix_len = if bytes[pos..].starts_with(b":https") {
            Some(6)
        } else if bytes[pos..].starts_with(b":http") {
            Some(5)
        } else {
            None
        };
        let Some(suffix_len) = suffix_len else {
            pos += 1;
            continue;
        };
        // Hacia atrás: contraseña, puerto (dígitos), pid (dígitos) y
        // nombre de proceso, separados por ':'.
        let password_end = pos;
        let mut fields: Vec<(usize, usize)> = Vec::new();
        let mut end = password_end;
        let mut valid = true;
        for _ in 0..4 {
            let mut start = end;
            while start > copied
                && bytes[start - 1] != b':'
                && !bytes[start - 1].is_ascii_whitespace()
            {
                start -= 1;
            }
            if start == end {
                valid = false;
                break;
            }
            fields.push((start, end));
            if start == copied || bytes[start - 1] != b':' {
                // Primer campo (proceso): no hay más ':' detrás.
                if fields.len() < 4 {
                    valid = false;
                }
                break;
            }
            end = start - 1;
        }
        // fields: [contraseña, puerto, pid, proceso]
        if valid && fields.len() == 4 {
            let digits = |range: (usize, usize)| {
                bytes[range.0..range.1]
                    .iter()
                    .all(|byte| byte.is_ascii_digit())
            };
            if digits(fields[1]) && digits(fields[2]) {
                out.push_str(&text[copied..fields[0].0]);
                out.push_str(REDACTED);
                copied = fields[0].1;
            }
        }
        pos += suffix_len;
    }
    out.push_str(&text[copied..]);
    out
}

/// Redacta secretos de un texto: claves `RGAPI-…`, valores tras
/// `password`/`bot-password`/`api-key`/`token`/`secret`… con `=` o
/// `:` (también en JSON y en query strings), tokens `Bearer` y
/// contraseñas de lockfile. El resto del texto queda intacto.
pub fn sanitize(text: &str) -> String {
    let text = sanitize_lockfiles(text);
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    while pos < bytes.len() {
        if let Some(end) = rgapi_range(bytes, pos) {
            out.push_str("RGAPI-");
            out.push_str(REDACTED);
            pos = end;
            continue;
        }
        if let Some((value_start, value_end)) = secret_value_range(bytes, pos) {
            out.push_str(&text[pos..value_start]);
            out.push_str(REDACTED);
            pos = value_end;
            continue;
        }
        if let Some((value_start, value_end)) = bearer_range(bytes, pos) {
            out.push_str(&text[pos..value_start]);
            out.push_str(REDACTED);
            pos = value_end;
            continue;
        }
        // Avanza un carácter UTF-8 completo.
        let ch_len = text[pos..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&text[pos..pos + ch_len]);
        pos += ch_len;
    }
    out
}

/// Datos que la app rellena para el informe. Todo texto libre: el
/// informe lo sanea entero antes de devolverlo, así que aquí puede
/// ir el resumen tal cual se muestra en la interfaz.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiagnosticsInput {
    pub app_version: String,
    pub os: String,
    /// Estado de conexión con el cliente de League.
    pub connection: String,
    /// Fase actual y cola, p. ej. «selección de campeón · Solo/Dúo».
    pub phase_queue: String,
    /// Versión de Data Dragon cargada, si hay.
    pub data_dragon: String,
    /// Estado por fuente: (nombre, estado), p. ej. («OP.GG», «ok»).
    pub sources: Vec<(String, String)>,
    /// Resumen del colector local.
    pub collector: String,
    /// Resumen de ajustes (sin secretos: AppSettings no los tiene).
    pub settings_summary: String,
}

/// Máximo de líneas del log que incluye el informe, pida lo que pida
/// el llamante: breve y compartible.
pub const MAX_DIAGNOSTICS_LOG_LINES: usize = 200;
/// Máximo de caracteres por línea del log en el informe.
const MAX_LOG_LINE_CHARS: usize = 500;

/// Informe breve en texto plano, listo para copiar/pegar en un issue:
/// cabecera con versión y estado, fuentes, y las últimas
/// `log_tail_lines` líneas del registro (saneadas; el log antiguo
/// pudo escribirse antes de que existiera el saneado).
pub fn build_diagnostics_report(
    input: &DiagnosticsInput,
    log_path: &Path,
    log_tail_lines: usize,
) -> String {
    let mut report = String::new();
    report.push_str("Informe de diagnóstico de Rift Companion\n");
    let line = |report: &mut String, label: &str, value: &str| {
        let value = if value.trim().is_empty() {
            "(sin datos)"
        } else {
            value.trim()
        };
        report.push_str(&format!("- {label}: {}\n", sanitize(value)));
    };
    line(&mut report, "Versión", &input.app_version);
    line(&mut report, "Sistema operativo", &input.os);
    line(&mut report, "Conexión con League", &input.connection);
    line(&mut report, "Fase/cola", &input.phase_queue);
    line(&mut report, "Data Dragon", &input.data_dragon);
    line(&mut report, "Colector", &input.collector);
    line(&mut report, "Ajustes", &input.settings_summary);
    if !input.sources.is_empty() {
        report.push_str("- Fuentes:\n");
        for (name, state) in &input.sources {
            report.push_str(&format!(
                "  - {}: {}\n",
                sanitize(name.trim()),
                sanitize(state.trim())
            ));
        }
    }

    let tail = log_tail_lines.min(MAX_DIAGNOSTICS_LOG_LINES);
    report.push_str(&format!("\nÚltimas líneas del registro (máx. {tail}):\n"));
    match std::fs::read_to_string(log_path) {
        Ok(content) => {
            let lines: Vec<&str> = content.lines().collect();
            if lines.is_empty() || tail == 0 {
                report.push_str("(registro vacío)\n");
            } else {
                for raw in &lines[lines.len().saturating_sub(tail)..] {
                    let clean = sanitize(raw);
                    let truncated: String = clean.chars().take(MAX_LOG_LINE_CHARS).collect();
                    report.push_str(&truncated);
                    if truncated.chars().count() < clean.chars().count() {
                        report.push('…');
                    }
                    report.push('\n');
                }
            }
        }
        Err(_) => report.push_str("(sin registro todavía)\n"),
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_riot_keys() {
        let text = "clave RGAPI-12345678-1234-1234-1234-123456789abc rechazada";
        let clean = sanitize(text);
        assert!(!clean.contains("12345678"), "{clean}");
        assert!(clean.contains("RGAPI-[redactado]"), "{clean}");
        assert!(clean.contains("rechazada"));
        // Sin cuerpo no se toca.
        assert_eq!(sanitize("prefijo RGAPI- a secas"), "prefijo RGAPI- a secas");
    }

    #[test]
    fn sanitizes_key_values() {
        for (raw, secret) in [
            ("password=hunter2 fin", "hunter2"),
            ("Password: hunter2", "hunter2"),
            ("bot-password=AbC123xyz; otro", "AbC123xyz"),
            ("api-key: xyz-999", "xyz-999"),
            ("api_key=xyz999&platform=euw1", "xyz999"),
            ("token: abc.def.ghi", "abc.def.ghi"),
            ("secret = shhh", "shhh"),
            (
                r#"{"password": "json-secreto", "user": "yo"}"#,
                "json-secreto",
            ),
            ("Authorization: Bearer tok_123", "tok_123"),
            ("passwd='con comillas'", "con comillas"),
        ] {
            let clean = sanitize(raw);
            assert!(!clean.contains(secret), "{raw} -> {clean}");
            assert!(clean.contains(REDACTED), "{raw} -> {clean}");
        }
        // El resto sobrevive: usuario, plataforma, texto normal.
        let clean = sanitize(r#"{"password": "x", "user": "fernando"}"#);
        assert!(clean.contains("fernando"), "{clean}");
        assert!(sanitize("api_key=xyz&platform=euw1").contains("platform=euw1"));
        // Palabras parecidas sin separador no se redactan.
        assert_eq!(
            sanitize("el tokenizer: 5 tokens y secretos: ninguno"),
            "el tokenizer: 5 tokens y secretos: ninguno"
        );
        // Idempotente.
        let once = sanitize("password=hunter2");
        assert_eq!(sanitize(&once), once);
    }

    #[test]
    fn sanitizes_lockfile_password() {
        let raw = "lockfile: LeagueClient:12345:54321:MiClaveSecreta:https leído";
        let clean = sanitize(raw);
        assert!(!clean.contains("MiClaveSecreta"), "{clean}");
        assert!(
            clean.contains("LeagueClient:12345:54321:[redactado]:https"),
            "{clean}"
        );
        // Una URL normal no se toca.
        assert_eq!(
            sanitize("ver https://example.com/x"),
            "ver https://example.com/x"
        );
    }

    #[test]
    fn report_has_no_secrets_and_limits_log_tail() {
        let dir =
            std::env::temp_dir().join(format!("rift-diag-report-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log_path = dir.join("rift-companion.log");
        let mut log = String::new();
        for i in 0..50 {
            log.push_str(&format!("2027-01-01 00:00:{i:02}Z evento {i}\n"));
        }
        log.push_str("2027-01-01 00:01:00Z fallo con RGAPI-secreto-total y password=hunter2\n");
        std::fs::write(&log_path, log).unwrap();

        let input = DiagnosticsInput {
            app_version: "0.13.0".into(),
            os: "Windows 11".into(),
            connection: "conectado".into(),
            phase_queue: "selección · Solo/Dúo".into(),
            data_dragon: "16.1.1".into(),
            sources: vec![
                ("OP.GG".into(), "ok".into()),
                ("Leaguepedia".into(), "rate limit, token: abc123".into()),
            ],
            collector: "1.234 partidas".into(),
            settings_summary: "plataforma euw1, api-key=xyz999".into(),
        };
        let report = build_diagnostics_report(&input, &log_path, 3);
        for secret in ["secreto-total", "hunter2", "abc123", "xyz999"] {
            assert!(!report.contains(secret), "{secret} en:\n{report}");
        }
        assert!(report.contains("Versión: 0.13.0"));
        assert!(report.contains("OP.GG: ok"));
        // Cola limitada a 3 líneas: están las dos últimas numeradas y
        // la del fallo, no las antiguas.
        assert!(report.contains("evento 49"));
        assert!(report.contains("evento 48"));
        assert!(!report.contains("evento 47"));
        assert!(!report.contains("evento 0\n"));

        // Sin archivo de log no rompe.
        let report = build_diagnostics_report(&input, &dir.join("no-existe.log"), 10);
        assert!(report.contains("(sin registro todavía)"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
