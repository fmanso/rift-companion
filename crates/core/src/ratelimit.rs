//! Limitador de ritmo para la API de Riot con clave personal.
//!
//! Límites oficiales de una clave personal: 20 peticiones/segundo y
//! 100 cada 2 minutos. Aquí se usan márgenes seguros (18/s y 90/2 min)
//! para no rozar el límite por relojes o ráfagas ajenas.
//!
//! La lógica es pura y el reloj se inyecta (`now_ms`), así que se testea
//! sin dormir: `reserve` devuelve cuántos milisegundos hay que esperar
//! antes de lanzar la petición y deja el hueco reservado.

use std::collections::VecDeque;

/// Ventanas (límite, ventana en ms) con margen sobre lo oficial.
pub const PERSONAL_KEY_WINDOWS: [(usize, u64); 2] = [(18, 1_000), (90, 120_000)];

#[derive(Debug, Clone)]
pub struct RateLimiter {
    windows: Vec<(usize, u64)>,
    /// Instantes reservados (ms), en orden creciente.
    stamps: VecDeque<u64>,
    pub total_reserved: u64,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::personal_key()
    }
}

impl RateLimiter {
    pub fn new(windows: Vec<(usize, u64)>) -> Self {
        Self {
            windows,
            stamps: VecDeque::new(),
            total_reserved: 0,
        }
    }

    pub fn personal_key() -> Self {
        Self::new(PERSONAL_KEY_WINDOWS.to_vec())
    }

    /// Reserva un hueco a partir de `now_ms` y devuelve la espera en ms
    /// antes de poder lanzar la petición. El hueco queda registrado, así
    /// que peticiones concurrentes se reparten los huecos sin solaparse.
    pub fn reserve(&mut self, now_ms: u64) -> u64 {
        let mut at = now_ms;
        loop {
            let mut moved = false;
            for &(limit, window_ms) in &self.windows {
                // Peticiones dentro de (at - window, at]: si ya hay `limit`,
                // hay que esperar a que la más antigua de esas salga.
                let in_window: Vec<u64> = self
                    .stamps
                    .iter()
                    .copied()
                    .filter(|&t| t <= at && at - t < window_ms)
                    .collect();
                if in_window.len() >= limit {
                    let oldest = in_window[in_window.len() - limit];
                    at = oldest + window_ms;
                    moved = true;
                }
            }
            if !moved {
                break;
            }
        }
        // Inserción ordenada: las reservas futuras pueden intercalarse.
        let pos = self
            .stamps
            .iter()
            .position(|&t| t > at)
            .unwrap_or(self.stamps.len());
        self.stamps.insert(pos, at);
        self.total_reserved += 1;
        self.prune(now_ms);
        at - now_ms
    }

    fn prune(&mut self, now_ms: u64) {
        let max_window = self.windows.iter().map(|w| w.1).max().unwrap_or(0);
        while let Some(&front) = self.stamps.front() {
            if front <= now_ms && now_ms - front >= max_window {
                self.stamps.pop_front();
            } else {
                break;
            }
        }
    }
}

/// Milisegundos Unix actuales, para alimentar el limitador en producción.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn burst_window_limits_per_second() {
        let mut limiter = RateLimiter::personal_key();
        // Las 18 primeras salen ya; la 19ª espera a que pase el segundo.
        for _ in 0..18 {
            assert_eq!(limiter.reserve(0), 0);
        }
        assert_eq!(limiter.reserve(0), 1_000);
        assert_eq!(limiter.reserve(0), 1_000);
        // Al llegar a t=1000 las primeras ya salieron de la ventana.
        assert_eq!(limiter.reserve(1_000), 0);
    }

    #[test]
    fn sustained_window_limits_per_two_minutes() {
        let mut limiter = RateLimiter::personal_key();
        // 90 peticiones repartidas sin tocar el límite por segundo.
        let mut t = 0u64;
        for _ in 0..90 {
            assert_eq!(limiter.reserve(t), 0);
            t += 1_000;
        }
        // La 91ª dentro de los 2 minutos espera a que la primera salga.
        let wait = limiter.reserve(90_000);
        assert_eq!(wait, 30_000);
        // A t=120 s la primera salió, pero la reservada para ese instante
        // ocupa el hueco: la siguiente espera 1 s más.
        assert_eq!(limiter.reserve(120_000), 1_000);
    }

    #[test]
    fn reservations_do_not_overlap_under_concurrency() {
        let mut limiter = RateLimiter::new(vec![(2, 10_000)]);
        assert_eq!(limiter.reserve(0), 0);
        assert_eq!(limiter.reserve(0), 0);
        assert_eq!(limiter.reserve(0), 10_000);
        assert_eq!(limiter.reserve(0), 10_000);
        assert_eq!(limiter.reserve(0), 20_000);
        assert_eq!(limiter.total_reserved, 5);
    }
}
