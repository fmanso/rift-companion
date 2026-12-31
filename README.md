# Rift Companion

Aplicación de escritorio nativa, rápida y ligera que prepara tu build durante
la selección de campeón de League of Legends: detecta tu campeón y rol en el
cliente, muestra una recomendación de runas, hechizos, objetos y orden de
habilidades, y la aplica al cliente con un clic.

Sin overlay dentro de la partida, sin lectura de memoria del juego y sin
telemetría. Es una app personal de código abierto (MIT).

## Qué hace (v0.2)

- **Solo Rankeds**: detecta la cola en el cliente (gameflow/lobby). Solo
  funcionan Ranked Solo/Dúo (420) y Ranked Flex (440), cada una con sus
  datos y su caché. En cualquier otro modo —ARAM, normal, URF…— la app
  avisa, no pide recomendaciones y desactiva Aplicar. Fuera de partida, la
  selección manual sigue usable para probar.
- **Detección automática**: sigue la fase del cliente y la selección de
  campeón a través de la API local del cliente (LCU), leyendo el `lockfile`
  que el propio cliente genera. Solo se conecta a `127.0.0.1`.
- **Recomendación con fuente etiquetada**: estadísticas y builds de OP.GG a
  través de su servidor MCP oficial, con caché local de 12 horas. Si OP.GG no
  responde, se usa la caché caducada (etiquetada como tal) o tus presets
  locales.
- **Aplicar con un clic**, con resultado por parte:
  - Página de runas propia «Rift Companion», creada o actualizada sin borrar
    nunca tus páginas. Si no hay hueco libre, te lo dice.
  - Hechizos de invocador en la selección actual.
  - Item set «Rift Companion» fusionado con los tuyos, que se preservan
    intactos. Si tus sets no se pueden leer, no se sobrescribe nada.
- **Selección manual** de campeón y rol para probar sin entrar en selección.
- **Counters y sinergias**: contra quién eres débil/fuerte y con quién
  rindes mejor, con winrate y muestra; si el enemigo de tu línea está
  entre los counters, se destaca.
- **Orden de habilidades** con prioridad y secuencia nivel a nivel, y
  botón «Ver en OP.GG» a la página de la recomendación.
- **Picks enemigos visibles** en la selección, tal como los muestra el cliente.
- **Registro de diagnóstico** local (`rift-companion.log` en el directorio
  de configuración) con conexión, cola, peticiones y resultados de aplicar.
  Sin datos sensibles. La ventana recuerda su posición entre sesiones.
- Iconos y datos estáticos de **Data Dragon**, con caché en disco.

## Compilar en Windows

Requisitos: [Rust](https://rustup.rs) estable. No hace falta nada más: la
interfaz es [Slint](https://slint.dev), compilada a código nativo.

```powershell
git clone https://github.com/fmanso/rift-companion.git
cd rift-companion
cargo build --release -p rift-companion
.\target\release\rift-companion.exe
```

También puedes descargar el `.exe` que genera la CI de GitHub Actions
(artefacto `rift-companion-windows`).

## Uso

1. Abre League of Legends y Rift Companion, en el orden que quieras.
2. Entra en selección de campeón: la app detecta tu pick (o tu intención) y
   tu rol, y carga la recomendación.
3. Pulsa **Aplicar al cliente**. El resultado de runas, hechizos y objetos se
   muestra por separado.
4. Sin cliente o para probar: activa **Selección manual**, elige campeón y
   rol, y pulsa **Actualizar recomendación**.

Si tu instalación de League está en una ruta no habitual, apunta la variable
de entorno `RIFT_COMPANION_LOCKFILE` al `lockfile` de tu cliente.

### Presets locales

La primera vez se crea `presets.json` en el directorio de configuración de la
app con un ejemplo (Ahri central). Edítalo para añadir tus campeones: es la
reserva cuando OP.GG no responde y no hay caché. El formato es el de
[`assets/presets.example.json`](assets/presets.example.json); los IDs son los
de Data Dragon.

## Privacidad

- Sin telemetría ni cuentas. La app solo habla con tres destinos: tu cliente
  de League en `127.0.0.1`, el MCP de OP.GG para pedir la recomendación y
  Data Dragon para iconos y datos estáticos.
- La contraseña del `lockfile` se usa en memoria contra loopback y nunca se
  guarda ni se envía fuera.
- Ninguna clave va en el repositorio. Cuando llegue el colector con la API de
  Riot, cada usuario usará su propia clave personal, guardada solo en su
  equipo.
- En Solo/Dúo, los aliados fuera de tu grupo llegan anonimizados por el
  propio cliente y la app no intenta identificarlos.

## Arquitectura

Workspace de Cargo con dos crates:

- `crates/core` (`rift-core`): lógica testeable sin interfaz — LCU, Data
  Dragon, cliente MCP de OP.GG con mapeador tolerante, caché y presets. La
  recomendación es un tipo normalizado detrás del trait
  `RecommendationProvider`, preparado para añadir el colector de Riot sin
  tocar la UI.
- `crates/app` (`rift-companion`): binario con la interfaz Slint, polling del
  cliente cada segundo y aplicación con un clic.

## Roadmap

- Colector con la API oficial de Riot: muestreo de partidas de tu bracket
  para tu pool de campeones, que irá tomando el relevo de OP.GG cuando la
  muestra local sea suficiente (comparación de fuentes etiquetada, sin
  mezclar poblaciones).
- Estadísticas personales e historial por campeón.
- Counters y sinergias en la selección, con la muestra siempre visible.
- Estadísticas postpartida.

## Atribuciones y aviso legal

- Interfaz construida con [Slint](https://slint.dev), bajo su licencia
  royalty-free para aplicaciones de escritorio.
- Estadísticas y builds: [OP.GG](https://op.gg), consultadas mediante su
  servidor MCP con caché local y atribución en la interfaz.
- Iconos y datos estáticos: Data Dragon de Riot Games.

Rift Companion no está afiliada ni respaldada por Riot Games ni por OP.GG.
League of Legends es una marca de Riot Games, Inc. La API local del cliente
(LCU) no tiene soporte oficial garantizado y puede cambiar sin aviso.

## Licencia

[MIT](LICENSE) © fmanso
