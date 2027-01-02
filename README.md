# Rift Companion

Aplicación de escritorio nativa, rápida y ligera que prepara tu build durante
la selección de campeón de League of Legends: detecta tu campeón y rol en el
cliente, muestra una recomendación de runas, hechizos, objetos y orden de
habilidades, y la aplica al cliente con un clic.

Sin overlay dentro de la partida, sin lectura de memoria del juego y sin
telemetría. Es una app personal de código abierto (MIT).

## Qué hace

La interfaz se organiza en tres secciones: **Partida** (selección en vivo:
build de un vistazo, orden de compra numerado y un botón, Aplicar),
**Progreso** (sesión, LP y pool) y **Ajustes** (clave de Riot, colector y
preferencias). El detalle —counters, sinergias, motivos, contraste de
fuentes— vive plegado a un clic. Diseño y decisiones en
[docs/ux-redesign.md](docs/ux-redesign.md).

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
  - Una única página de runas gestionada, renombrada en cada aplicación
    según campeón y rol («RC · Warwick JG», dentro del límite de 22
    caracteres del cliente), creada o actualizada sin borrar nunca tus
    páginas. Si no hay hueco libre, te lo dice. La página legada
    «Rift Companion» de versiones anteriores se migra, no se duplica.
  - Hechizos de invocador en la selección actual.
  - Un único item set gestionado («Rift Companion · Warwick Jungla ·
    OP.GG» o «· Local»), fusionado con los tuyos, que se preservan
    intactos. Si tus sets no se pueden leer, no se sobrescribe nada.
- **Aplicación automática opcional** (desactivada por defecto): si la
  activas, en selección ranked aplica la variante recomendada en
  cuanto está lista, una vez por campeón+rol+modo+fuente+variante.
  Nunca en fase de baneos ni fuera de Rankeds, y si aplicas a mano en
  esa selección no sobrescribe tu elección.
- **Selección manual** de campeón y rol para probar sin entrar en selección.
- **Counters y sinergias**: contra quién eres débil/fuerte y con quién
  rindes mejor, con winrate y muestra; si el enemigo de tu línea está
  entre los counters, se destaca.
- **Orden de habilidades** con prioridad y secuencia nivel a nivel, y
  botón «Ver en OP.GG» a la página de la recomendación.
- **Picks enemigos visibles** en la selección, tal como los muestra el cliente.
- **Asistente de draft (v0.5)**: detecta la fase de baneos/picks y los
  bans y picks de ambos equipos con posiciones. Sugiere baneos desde los
  counters débiles de tu pool (dato local con n≥30 y OP.GG, reutilizando
  la caché de 12 h y con un máximo de 3 peticiones nuevas por selección),
  excluyendo lo ya baneado/elegido y tu propia pool, cada uno con su
  motivo y muestra. Ordena tu pool para tu rol con puntuación desglosada
  —matchup contra el enemigo de tu línea, sinergia con aliados visibles,
  tu winrate personal reciente y encaje de composición—; lo que no tiene
  datos se marca «sin datos», nunca se inventa. El análisis de
  composición (reparto de daño, frontline, CC, curación y supresión
  enemigas) es una heurística desde Data Dragon y tablas explícitas, y
  se etiqueta como tal.
- **Variantes de build (v0.8)**: en Partida, selector compacto sobre la
  build con hasta seis opciones, cada una con fuente, winrate/muestra
  cuando existen, una línea de cuándo elegirla y qué cambia respecto a
  la principal. **Principal**: la que manda según la regla de fuente.
  **Contra este equipo**: la adaptación situacional (botas según daño
  enemigo, anti-curación, QSS/velo, penetración) promovida a variante
  completa; solo aparece con enemigos visibles y un ajuste real, y es
  la **Recomendada** —con su motivo en una línea— cuando el draft la
  justifica. **Mayor winrate**: la página de runas de tu colector local
  con mejor winrate ajustado (shrinkage) y muestra suficiente (n≥50),
  solo si difiere de la principal y la supera; de OP.GG no se construye
  porque su respuesta no trae variantes completas con winrate y no se
  inventan estadísticas — sin muestra local, la app lo dice en el
  plegable de fuente. Cambiar de variante no refetchea nada; el botón
  principal aplica la seleccionada, y la página/item set llevan la
  variante en el nombre («RC · Warwick JG VS», «… · Contra este
  equipo»). El contraste de fuentes sigue en su plegable, salvo cuando
  el contraste local es en sí la variante Mayor winrate.
- **Experimental off-meta (v0.16)**: una variante más en el selector,
  descubierta desde los datos: una pieza poco jugada —página de runas,
  primer objeto/set de núcleo de OP.GG si su respuesta trae
  alternativas con play/win/pick_rate, o página/objeto final poco
  frecuente en tu bracket desde el colector— que rinde igual o mejor
  que la principal en winrate ajustado (shrinkage). Criterio: pick o
  cuota <15 % (o como mucho la mitad que la principal, nunca ≥35 %) y
  muestra suficiente (OP.GG n≥1000, tu bracket n≥50). Solo cambia la
  pieza que la fuente sostiene, con fuente, pick, winrate y muestra en
  la nota; si ambas fuentes dan candidata manda la de mayor muestra y
  la otra se menciona sin mezclarse. Nunca es la recomendada ni la
  elige el auto-aplicar; la página se nombra «RC · Warwick JG EXP».
  Sin candidata, el plegable de fuente lo dice: sin off-meta con
  muestra suficiente. Desde la v0.17 también entran las alternativas
  de cuarto/quinto objeto de OP.GG (listas por hueco con
  pick/win/muestra), comparadas contra la opción principal de su
  mismo hueco: la Experimental puede salir en el selector manual,
  sin colector ni draft. Desde la v0.18 compite también
  [Coachless.gg](https://coachless.gg): opciones por hueco (inicio,
  1.º/2.º/3.º/4.º+ objeto, botas y hechizos) ordenadas por WPA
  —Win Probability Added, cuánto sube la probabilidad de victoria
  frente a lo esperado antes de comprar, corrigiendo el sesgo de
  comprar cuando ya vas ganando— desde partidas Emerald+. Candidata
  si es rara con el mismo criterio, n≥1000, WPA ≥+0,5 y mejor que
  la opción principal de su hueco; la nota lleva WPA, cuota y
  muestra, la atribución «Datos: Coachless.gg (WPA, Emerald+)» y el
  botón de enlace pasa a «Ver en Coachless». Se pide en segundo
  plano tras la recomendación, con caché de 24 h por campeón+rol y
  sin cuentas ni cookies; las funciones Pro de Coachless (matchup,
  multiparche, skill order) no se tocan. Ajuste «Usar Coachless
  para la Experimental» en Preferencias, activado por defecto:
  desactivado, no se le pide nada. Si su API no oficial falla o
  cambia, la Experimental sigue saliendo de OP.GG o de tu bracket.
- **Challenger (v0.17)**: una variante más con la build que OP.GG
  agrega solo de Challenger (parámetro `tier`), con caché separada
  por tier y el mismo TTL que la principal. Solo si difiere de la
  principal y con muestra mínima (n≥100: en campeones poco jugados
  ese tier tiene un puñado de partidas y sería ruido). Nunca es la
  recomendada automática —es para probar— y la página se nombra
  «RC · Warwick JG CH». Sin datos Challenger, no aparece.
- **Interfaz responsive y tooltips (v0.17)**: a anchos estrechos
  (<1120px) el raíl de draft/matchups pasa debajo de la build en el
  mismo scroll en vez de cortarse, y la cabecera envuelve sin
  solapar el winrate con «Automático». El tooltip es ahora una
  tarjeta opaca de máximo 340px anclada junto al icono (debajo si
  cabe, encima si no, recortada a los bordes), con icono, nombre,
  coste/enfriamiento como pastilla, estadísticas en líneas cortas y
  descripción completa; se oculta con un pequeño retardo para no
  parpadear entre iconos. Los nombres de runas, objetos y hechizos
  de la build se muestran en español (es_ES de Data Dragon) cuando
  están disponibles, con respaldo en inglés.
- **Meta y pro (v0.9)**: en Progreso, tarjeta **Meta** con la tier list
  de OP.GG por carril (tier, ranking, winrate y pickrate; tu pool
  destacada con ★), con caché de 24 h y selector de rol. Al cambiar de
  parche, si un campeón de tu pool sube/baja de tier o mueve su winrate
  ≥1,5 puntos, sale una línea de aviso por campeón, solo en ese cambio.
  Tarjeta **Pro · tu pool** con partidas, winrate, runa clave, parche y
  objetos más usados en competición profesional desde
  [Leaguepedia](https://lol.fandom.com) (datos CC BY-SA, atribución en
  la interfaz), con consultas espaciadas y caché en disco de días. Y en
  el selector de variantes, **Pro**: build profesional completa (runas,
  hechizos y objetos más frecuentes) solo si hay al menos 3 partidas
  pro recientes (≤120 días) del campeón y rol; nunca es la recomendada
  automática y la página se nombra «RC · Warwick JG PRO». Sin cuenta de
  Fandom se consulta en anónimo (caché 7 días); con cuenta gratuita y
  *bot password* —guardada en el almacén de credenciales, nunca en
  archivos— la caché es de 3 días y Fandom limita menos. Se configura
  en Ajustes → Leaguepedia (pro), con botón para crear la bot password.
- **Ventana sin marco (v0.5)**: sin la barra de ventana de Windows;
  barra de título propia integrada con estado de conexión y botones de
  minimizar/maximizar/cerrar, arrastre desde la barra, doble clic para
  maximizar, redimensión por los bordes y esquinas redondeadas.
- **Registro de diagnóstico** local (`rift-companion.log` en el directorio
  de configuración) con conexión, cola, peticiones y resultados de aplicar.
  Sin datos sensibles. La ventana recuerda su posición entre sesiones.
- Iconos y datos estáticos de **Data Dragon**, con caché en disco.
- **Tu capa personal (v0.3, opcional)**: con tu clave de la API oficial de
  Riot, la tarjeta «Tu perfil» muestra tu rango en el modo actual, tu
  maestría con el campeón elegido y tus estadísticas recientes con él
  (partidas, winrate, KDA, CS/min de tus últimas 50 partidas de la cola,
  cacheadas en local para no repedirlas).
  Al terminar una partida, resumen postpartida con tu build final frente a
  la recomendada. Sin clave, la app funciona igual que antes y no hace
  ninguna llamada a Riot.
- **Colector local (v0.4, opcional)**: muestrea partidas ranked de tu
  bracket para tu pool de campeones y construye agregados propios (runas,
  hechizos, objetos, orden de habilidades, matchups). Con muestra local
  ≥ 500 partidas campeón/rol/parche/modo, la recomendación local manda y
  OP.GG queda como contraste etiquetado; con menos, manda OP.GG y la local
  se muestra como contraste con su n. Nunca se promedian fuentes.
- **Sesión, LP y panel de pool (v0.6, con clave)**: instantáneas de tu
  liga por modo guardadas en el SQLite local al arrancar, al terminar
  cada partida ranked y como máximo cada 15 minutos con la app abierta
  (las idénticas seguidas no se duplican). La tarjeta «Sesión de hoy»
  muestra tu W-L del día natural, tu racha, el LP neto por modo —contra
  la última instantánea de ayer si existe; si no, «desde que abriste la
  app», y sin referencia no se inventa ningún número— y tus últimas
  partidas de hoy. La gráfica de LP dibuja los últimos 30 días por modo
  (Solo/Dúo o Flex) con los cambios de rango etiquetados. El «Panel de
  tu pool» resume tu rendimiento con cada campeón de la pool en el modo
  elegido (partidas, winrate, KDA, CS/min, daño/min y mejor/peor matchup
  personal con n≥3, etiquetado como muestra pequeña), ordenado por
  partidas y winrate. Tus partidas se cachean en local (resumen sin
  PUUIDs) y solo se descargan las nuevas. Sin clave no hay llamadas a
  Riot y las tarjetas muestran lo guardado en local, si lo hay.
- **Colector automático y cobertura (v0.10, opcional)**: ajuste
  «Recolectar automáticamente», desactivado por defecto. Con clave y pool,
  lanza una tanda cada 45 minutos mientras la app está abierta —al abrir,
  si la última tanda registrada fue hace más de 45 minutos— y se pausa si
  entras en selección o partida, para que tus peticiones interactivas
  tengan prioridad sobre el limitador compartido; reintenta a los 2
  minutos de terminar. Nunca arranca sin clave, sin pool o con el ajuste
  apagado, y se detiene al desactivarlo. El panel **Cobertura de tu pool**
  (Ajustes → Colector local) enseña por campeón y rol la muestra del
  parche actual con barras hacia n=50 (variante Mayor winrate) y n=500
  (manda lo local), la muestra del parche anterior sin sumarla, partidas
  totales y del parche, última tanda y una estimación de tandas restantes
  solo cuando hay ganancia observada en tandas anteriores. Con algún
  campeón por debajo de n=50, las semillas también vienen de las
  divisiones vecinas de tu bracket (el propio conserva dos tercios).
- **Guardarraíl opcional (v0.6)**: aviso en la app tras X derrotas
  seguidas o Y partidas ranked hoy, configurable y apagado por defecto
  (0 = apagado). Sale una vez por umbral y día, sin sonidos ni bloqueos:
  no impide jugar ni aplicar builds.
- **Distribución, actualización y bandeja (v0.11)**: las versiones se
  publican como releases de GitHub con `rift-companion-windows.zip`
  (ejecutable con icono, README y LICENSE; sin instalador). Al arrancar,
  como mucho una vez al día, la app consulta sin clave la última release
  y, si es más nueva, muestra un aviso discreto; desde la v0.13 ese
  aviso permite descargar e instalar con un clic (ver el punto de
  madurez) y nada se descarga sin pulsar. La comprobación se puede
  desactivar en Ajustes → Preferencias. Hay icono en la bandeja del sistema (clic para abrir;
  menú con Abrir y Salir). Con «Minimizar a la bandeja» activado
  (desactivado por defecto), minimizar o cerrar oculta la ventana y la
  app sigue viva —útil con el colector automático—; salir de verdad es
  Bandeja → Salir. Atajo global **Ctrl+Alt+R** para mostrar/ocultar la
  ventana, solo en Windows y desactivable en Preferencias; si otra app
  ya usa la combinación, queda anotado en el registro y todo sigue igual.

- **Análisis postpartida profundo (v0.12, con clave)**: en Progreso,
  tarjeta con selector entre tus últimas 5 partidas ranked. Descarga la
  timeline de la partida elegida una vez y guarda el análisis derivado
  en local (nunca la timeline cruda, que trae PUUIDs ajenos): gráfica de
  diferencia de oro de equipos por minuto con el cero marcado y marcas
  de objetivos, lectura breve por reglas con solo hechos de los datos
  (oro contra tu rival al 15, muertes tempranas, dragones, primer
  Barón, remontadas) y detalle plegado con tú contra tu rival de línea
  al 10/15/20/final, minutos de asesinatos y muertes, objetivos con su
  minuto y comparación con tu bracket local (CS/min, daño/min, KDA y
  oro al 15 contra la media de tu colector para ese campeón+rol+modo+
  parche, solo con muestra n≥50 y etiquetada; sin muestra se dice
  cuánta hay). Sin clave, la tarjeta lo dice en una línea y el análisis
  ya cacheado sigue visible.
- **Madurez (desde la v0.13)**: el aviso de actualización gana un botón
  **Descargar e instalar**: descarga el zip de la release oficial,
  verifica su origen y su digest antes de instalar nada, y solo cuando
  lo pulsas; «Ver release» y «Ahora no» siguen ahí, y la comprobación
  se puede desactivar en Preferencias. En Ajustes, tarjeta **Copia y
  diagnóstico**: exportar una copia de seguridad de la app **sin
  claves** (ni la de Riot ni la bot password viajan en la copia),
  restaurar una copia desde su ruta —antes se guarda una copia previa
  de lo actual y el cambio se aplica al reiniciar— y **Copiar
  diagnóstico**, un resumen sin claves ni contraseñas para pegarlo al
  pedir ayuda. Y en Preferencias, **tamaño de letra** 100 % / 110 % /
  125 % para toda la interfaz, guardado entre sesiones.
- **Profundidad de draft y matchup (v0.14)**: en selección ranked, en
  cuanto se conoce tu rival de línea aparece la tarjeta **Tu línea**
  con el winrate del cruce y su muestra —local si el colector tiene
  n≥30 en ese cruce, si no el counter de OP.GG, siempre etiquetado y
  sin mezclar fuentes— y un detalle plegable con la diferencia media
  de oro/CS/XP al minuto 15 en tu bracket (desde las timelines del
  colector, solo con n≥10), qué página de runas y qué primer objeto
  rinden mejor en ese cruce según los agregados locales (con su n y
  shrinkage; sin muestra suficiente no se propone nada) y tu
  historial personal contra ese campeón. Sin rival visible la tarjeta
  no ocupa sitio. La build gana **Componentes y vueltas a base**
  (plegado): componentes del primer objeto y de las botas con precios
  de Data Dragon, qué comprar al volver con 450/900/1300 de oro, qué
  priorizar por detrás (defensivo temprano) o por delante; el item
  set aplicado lleva un único bloque **Componentes** tras Inicio —no
  uno por vuelta, para no liar la tienda— con esos componentes en
  orden de prioridad. Y el asistente de draft añade una línea con el
  **hueco principal de tu equipo** (frontline, daño mágico/físico,
  engage o CC duro, heurística etiquetada) y si algún campeón de tu
  pool en tu rol lo cubre.

- **Aprendizaje, parche y tooltips (v0.15)**: en Progreso, tarjeta
  **Plan de la semana** construida solo con tus datos —mejor y peor
  campeón de tu pool con muestra, matchup que te cuesta, tendencia
  entre semanas (CS/min, muertes, daño) y LP de 7 días— y **una**
  recomendación accionable derivada de esas cifras; sin muestra
  suficiente dice qué falta (partidas con tu pool o colector) en vez
  de dar consejos genéricos. Al cambiar de parche aparece **Cambios
  del parche para tu pool**, descartable: compara los datos estáticos
  de Data Dragon del parche anterior contra el actual (versiones
  concretas, con caché) y lista estadísticas base, descripciones de
  habilidades y runas que cambiaron, y costes de los objetos de tu
  build; sin datos del parche anterior lo dice sin inventar. Y en la
  build, pasar el ratón o tocar un objeto, runa o hechizo muestra su
  **tooltip** —nombre, coste o enfriamiento y descripción breve en
  español desde Data Dragon (es_ES), con respaldo en inglés
  etiquetado— en una tarjeta flotante que no tapa el botón Aplicar.

## Compilar en Windows

Requisitos: [Rust](https://rustup.rs) estable. No hace falta nada más: la
interfaz es [Slint](https://slint.dev), compilada a código nativo.

```powershell
git clone https://github.com/fmanso/rift-companion.git
cd rift-companion
cargo build --release -p rift-companion
.\target\release\rift-companion.exe
```

La forma normal de usarla es descargar `rift-companion-windows.zip` de
la [última release](https://github.com/fmanso/rift-companion/releases/latest),
descomprimirlo y ejecutar `rift-companion.exe`. La CI de cada commit
sigue generando el artefacto `rift-companion-windows` para pruebas.

### Publicar una release

1. Sube la versión en `crates/app/Cargo.toml` y `crates/core/Cargo.toml`
   (la misma en ambos) y commitea el cambio.
2. Empuja una etiqueta que coincida: `git tag v0.11.0 && git push origin v0.11.0`.
3. El workflow `.github/workflows/release.yml` comprueba que la etiqueta
   coincide con la versión del paquete, pasa los tests, compila en
   Windows, empaqueta el zip y crea la release con notas generadas desde
   los commits desde la etiqueta anterior. Si la etiqueta no coincide,
   el workflow falla sin publicar nada. Si la firma con SignPath está
   configurada (variables `SIGNPATH_*` del repo), el ejecutable se
   firma antes de empaquetarlo y hay que aprobar la solicitud en
   SignPath; si no, la release sale sin firmar y lo dice en el log y en
   las notas. Alta y detalle en [docs/signing.md](docs/signing.md).

El icono (cristal dorado sobre azul marino) va embebido en el `.exe` y es
el que muestra la ventana en la barra de tareas. Se regenera con
`python3 assets/make_icon.py` (requiere Pillow), que produce
`assets/icon.svg`, `assets/icon.png` y `assets/icon.ico`.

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

### Tu clave de Riot y el colector local (v0.3/v0.4)

La capa personal y el colector usan la **API oficial de Riot** con tu
propia clave. Sin clave, la app no hace ninguna llamada a Riot y funciona
como en la v0.2.

1. Consigue una clave en
   [developer.riotgames.com](https://developer.riotgames.com): la clave de
   desarrollo caduca a las **24 horas** (habrá que regenerarla a diario);
   para uso continuado registra una **clave personal** en el portal, que
   no caduca así. Los límites de una clave personal son 20 peticiones/s y
   100 cada 2 minutos; la app se autorregula con margen (18/s y 90/2 min)
   y respeta los `Retry-After` de Riot.
2. En **Ajustes de la API de Riot**, pega la clave y pulsa **Probar
   conexión**. Si el cliente de League está abierto, la región y tu Riot
   ID se autodetectan desde él; si no, elige plataforma y escribe tu Riot
   ID a mano como respaldo. Si la conexión funciona, la clave se guarda en
   el **almacén de credenciales del sistema** (Credential Manager en
   Windows, Keychain en macOS, Secret Service en Linux), nunca en archivos
   de la app ni en el log. Puedes borrarla desde los mismos ajustes.
3. En **Colector local**, define tu pool (un «Campeón Rol» por línea, o
   «Proponer desde mi maestría» y ajusta) y pulsa **Iniciar colector**,
   o activa **Recolectar automáticamente** para tandas cada 45 minutos
   con la app abierta (se pausa en selección y partida). Muestrea semillas de tu tier/división (tu rango
   real si hay perfil; si no, el respaldo manual de los selectores), pide
   sus partidas recientes de la cola elegida y procesa las del parche
   actual, con timeline solo si juega un campeón de tu pool. Puedes
   detenerlo cuando quieras: lo muestreado queda en una base de datos
   SQLite local y al reanudar no se reprocesa nada. Una tanda procesa
   hasta 200 partidas nuevas; con el ritmo de la clave personal eso lleva
   del orden de diez minutos. Para llegar a n=500 en un campeón de la
   pool harán falta varias tandas repartidas en días (las semillas no se
   reescanean antes de 6 horas). El panel de cobertura estima cuántas
   tandas faltan con la ganancia media observada de tus tandas; sin
   ganancia registrada no estima nada.
4. La regla de fuente es fija y visible en la interfaz: muestra local
   ≥ 500 → manda tu colector (etiquetado «Local · parche X · n=…») y OP.GG
   queda como contraste; muestra menor → manda OP.GG y la local se enseña
   como contraste con su n. Puedes ver la otra y aplicarla con el botón de
   contraste. Las builds locales se eligen por popularidad con winrate
   ajustado (shrinkage), no por winrate crudo.

Todo lo del colector queda en tu equipo: la base de datos guarda
observaciones de partida (campeón, rol, victoria, runas, hechizos,
objetos, rival de línea), sin nombres ni PUUIDs de otros jugadores. En la
misma base local viven tus instantáneas de liga y los resúmenes de tus
propias partidas (campeón, resultado, KDA, rival de línea), también sin
PUUIDs.

### Presets locales

La primera vez se crea `presets.json` en el directorio de configuración de la
app con un ejemplo (Ahri central). Edítalo para añadir tus campeones: es la
reserva cuando OP.GG no responde y no hay caché. El formato es el de
[`assets/presets.example.json`](assets/presets.example.json); los IDs son los
de Data Dragon.

## Privacidad

- Sin telemetría ni cuentas. La app solo habla con estos destinos: tu
  cliente de League en `127.0.0.1`, el MCP de OP.GG para pedir la
  recomendación y la tier list, Data Dragon para iconos y datos
  estáticos, Leaguepedia (`lol.fandom.com`) para datos pro con caché de
  días, la API pública de GitHub (`api.github.com`, solo para saber si
  hay una release nueva, como mucho una vez al día y desactivable, y
  para bajar el zip de esa release si pulsas «Descargar e instalar»,
  verificando su origen y su digest) y, solo si configuras tu clave, la
  API oficial de Riot (`*.api.riotgames.com`).
- La contraseña del `lockfile` se usa en memoria contra loopback y nunca se
  guarda ni se envía fuera.
- Ninguna credencial va en el repositorio ni en archivos de la app: tu
  clave de Riot vive en el almacén de credenciales del sistema y solo
  viaja en la cabecera `X-Riot-Token` hacia Riot; la bot password de
  Fandom, si la configuras, vive en el mismo almacén y solo viaja en el
  login contra `lol.fandom.com`. Los agregados del colector quedan en
  una base de datos SQLite local, sin nombres ni PUUIDs de otros jugadores.
- En Solo/Dúo, los aliados fuera de tu grupo llegan anonimizados por el
  propio cliente y la app no intenta identificarlos.

## Arquitectura

Workspace de Cargo con dos crates:

- `crates/core` (`rift-core`): lógica testeable sin interfaz — LCU, Data
  Dragon, cliente MCP de OP.GG con mapeador tolerante, cliente de la API
  oficial de Riot con limitador de ritmo, colector local con almacén
  SQLite, sesión/LP/panel personal, plan de aprendizaje, notas de parche, meta de OP.GG, cliente Cargo de
  Leaguepedia, comprobación de actualizaciones, caché, presets y ajustes. La recomendación es un tipo normalizado
  detrás del trait `RecommendationProvider`; el proveedor compuesto aplica
  la regla de fuente (local ≥ 500 manda, si no OP.GG) y devuelve la otra
  como contraste etiquetado.
- `crates/app` (`rift-companion`): binario con la interfaz Slint, polling del
  cliente cada segundo y aplicación con un clic.

## Roadmap

- Sinergias locales y orden de compra completo en el item set.
- Historial personal más amplio y evolución por parche.

## Atribuciones y aviso legal

- Interfaz construida con [Slint](https://slint.dev), bajo su licencia
  royalty-free para aplicaciones de escritorio.
- Estadísticas y builds: [OP.GG](https://op.gg), consultadas mediante su
  servidor MCP con caché local y atribución en la interfaz.
- Datos de competición profesional: [Leaguepedia](https://lol.fandom.com),
  contenido bajo licencia CC BY-SA, consultado vía su API Cargo con
  caché local, consultas espaciadas y atribución en la interfaz.
- Iconos y datos estáticos: Data Dragon de Riot Games. La capa personal y
  el colector usan la API oficial de Riot con tu propia clave.

Rift Companion no está afiliada ni respaldada por Riot Games, OP.GG ni Leaguepedia/Fandom.
League of Legends es una marca de Riot Games, Inc. La API local del cliente
(LCU) no tiene soporte oficial garantizado y puede cambiar sin aviso.

## Code signing policy

**Estado actual: las releases se publican sin firmar.** El workflow de
release ya está preparado para firmar con SignPath, pero el alta en
SignPath Foundation aún no está completada; hasta entonces, cada
release lo indica en sus notas. Esta sección describe la política que
regirá cuando la firma esté activa (pasos y detalle en
[docs/signing.md](docs/signing.md)):

- Free code signing provided by [SignPath.io](https://about.signpath.io),
  certificate by [SignPath Foundation](https://signpath.org).
- Solo se firma `rift-companion.exe`, construido por GitHub Actions
  desde el código de este repositorio en runners alojados por GitHub.
  Nunca se firman binarios de terceros ni compilaciones locales.
- Cada release firmada requiere aprobación manual en SignPath de una
  persona aprobadora antes de publicarse; el CI solo envía la
  solicitud.
- Roles: autores, revisores y aprobadores son responsabilidad del
  mantenedor del proyecto; las contribuciones de quien no sea
  committer pasan revisión del mantenedor antes de integrarse. Todas
  las personas del equipo usan MFA en GitHub y en SignPath.

## Licencia

[MIT](LICENSE) © fmanso
