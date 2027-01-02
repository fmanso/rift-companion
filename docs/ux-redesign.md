# Rediseño UX/UI — Rift Companion

## El problema

La interfaz creció por versiones apilando tarjetas: sidebar con ajustes,
colector, pool y guardarraíl; columna principal con conexión,
recomendación, counters, sinergias, draft, situacional, perfil, sesión,
gráfica de LP, panel de pool y postpartida. Todo visible a la vez,
mucho texto explicativo y jerarquía débil. En selección de campeón, que
es donde la app vive, había que buscar la build entre el ruido.

## Principios

1. **Una tarea por sección.** Partida para jugar, Progreso para revisar,
   Ajustes para configurar. Nada de mezclar configuración con la
   selección en vivo.
2. **De un vistazo en selección.** Campeón, rol, fuente, winrate y un
   único botón principal (Aplicar) siempre visibles arriba. La build en
   iconos con nombres cortos; el detalle, plegado.
3. **Texto mínimo.** Etiquetas cortas, números grandes, motivos en una
   línea. Las explicaciones largas solo donde se configura (Ajustes) o
   tras un plegable.
4. **Estados vacíos con una acción.** Sin cliente, modo no soportado,
   sin clave o sin datos: qué pasa y qué hacer, en dos líneas.
5. **Nada se pierde.** Todo lo que había sigue existiendo; lo secundario
   baja un nivel (plegable o pestaña), no desaparece.

## Mapa de navegación

### Partida (pestaña por defecto)
- Cabecera: icono y nombre del campeón, rol, insignia de fuente
  (OP.GG / local / caché / preset, con parche y muestra), winrate,
  botón **Aplicar al cliente**, casilla de auto-aplicar y enlace a OP.GG.
- Barra fina de selección manual (campeón, rol, actualizar).
- Columna principal — la build:
  - Selector de variantes (v0.8) cuando hay más de una: tarjetas
    pequeñas con título, fuente/WR/muestra e insignia «Recomendada»;
    debajo, una línea con cuándo elegirla, el motivo de la
    recomendación y qué cambia. La build mostrada y el botón Aplicar
    son los de la variante seleccionada.
  - Runas en dos filas (rama principal / secundaria + estadísticas).
  - Hechizos y orden de habilidades (prioridad grande; nivel a nivel
    plegado).
  - Inicio, **orden de compra numerado**, «Componentes y vueltas a
    base» plegado (v0.14: componentes con precios, escenarios
    450/900/1300 y prioridad por detrás/por delante) y situacionales
    como opciones.
  - «Tú con este campeón» (rango, maestría, tus resultados) o la
    invitación a configurar la clave.
  - Fuente y contraste, plegado.
- Raíl derecho — el contexto:
  - Asistente de draft cuando hay selección: fase, baneos sugeridos,
    enemigos visibles y una línea con el hueco principal de tu
    equipo y si tu pool lo cubre (v0.14, heurística etiquetada);
    ranking de pool y composiciones plegados. (El ajuste situacional
    ya no vive aquí: es la variante «Contra este equipo» del
    selector, v0.8.)
  - «Tu línea» (v0.14) solo cuando el rival de línea ya se conoce:
    winrate del cruce etiquetado por fuente y detalle plegable
    (diferencias al 15, runas/primer objeto del cruce, tu historial).
    Sin rival visible no ocupa sitio.
  - Débil contra / Fuerte contra (con el rival de línea destacado);
    sinergias plegadas.
- Avisos: modo no soportado y guardarraíl como bandas claras arriba.

### Progreso
- Selector Solo/Dúo · Flex.
- Sesión de hoy (W-L, racha, LP neto, últimas partidas) y última
  partida.
- Gráfica de LP de 30 días y panel de tu pool.
- Análisis postpartida (v0.12): selector de las últimas 5 partidas,
  gráfica de diferencia de oro con cero y marcas de objetivos, lectura
  breve por reglas a la vista y detalle plegado (rival de línea,
  objetivos, comparación con tu bracket local n≥50).
- Meta (v0.9): tier list OP.GG por rol con selector, pool destacada
  con ★ y aviso de cambios de parche solo al cambiar de parche.
- Pro · tu pool (v0.9): resumen profesional por campeón de la pool
  con atribución Leaguepedia (CC BY-SA).

### Ajustes
- Clave de Riot (guardar, probar, borrar), plataforma y Riot ID de
  respaldo.
- Preferencias: auto-aplicar y guardarraíl.
- Colector local: pool editable, propuesta desde maestría, bracket,
  modo, iniciar/detener y progreso.
- Leaguepedia (pro) (v0.9): usuario Fandom + bot password en el
  almacén del sistema, probar/borrar y enlace a crear la bot password;
  sin cuenta, modo anónimo explicado en una línea.
- Acerca de y atribuciones.

La barra de título propia muestra icono, nombre, cola detectada y fase
del draft. La navegación lateral muestra el estado de conexión con el
cliente y un punto en «Partida» cuando hay selección en curso y estás
en otra pestaña. La ventana sin marco, el arrastre, los botones de
ventana, la posición recordada y el icono se mantienen.

## Regla de orden de compra

La build es una secuencia de compra, no una lista de objetos finales:

**Inicio → primer objeto → botas → resto del núcleo → situacionales
(opciones, no pasos).**

- Las botas tier 2 viven fuera del núcleo (`boots_item_id`) y su sitio
  en la secuencia lo marca `purchase_order_ids`. Nunca aparecen en
  último lugar si hay núcleo: el fallo histórico era añadirlas al final
  del núcleo de OP.GG.
- Con OP.GG se respeta el orden de `core_items` y las botas se colocan
  tras el primer objeto.
- Con el colector local, el orden sale de las posiciones medias de
  compra observadas en los timelines; si las botas se compran antes
  del primer objeto de forma habitual, van antes.
- La variante situacional sustituye las botas en su misma posición de
  la secuencia.
- El item set aplicado al cliente refleja los mismos bloques
  (Inicio / Primer objeto / Botas / Núcleo / Situacionales), porque es
  lo que se ve en la tienda. Desde la v0.14 lleva además un único
  bloque **Componentes** tras Inicio —no uno por vuelta a base, para
  no liar la lectura— con los componentes del primer objeto y de las
  botas en orden de prioridad (precios de Data Dragon; sin datos de
  precio, el objeto queda fuera).
- Las recomendaciones antiguas en caché (botas dentro del núcleo) se
  normalizan al leerlas: `normalize_purchase_order` es idempotente.

## Sistema visual

- Paleta: fondo azul marino, superficies en dos niveles, borde dorado
  tenue, texto en tres niveles, acentos dorado y teal, y colores
  semánticos de éxito, aviso y error. Definida una sola vez en el
  global `Theme` de `app.slint`.
- Tipografía: 26 título, 15 sección, 13 cuerpo, 11 pie/etiqueta.
- Espaciados en múltiplos de 2 (6/8/12/14/16/20), radios 14/9.
- Componentes reutilizables: tarjeta, botón primario/secundario,
  segmentado, insignia, plegable, estado vacío, fila de iconos, lista
  de matchups, secuencia de compra numerada, banda de aviso y
  navegación con iconos dibujados (sin emojis).
- Los controles estándar de Slint (combos, campos, casillas) se fuerzan
  a esquema oscuro para que no desentonen.
- Layout sin cortes: navegación fija de 184 px, contenido flexible con
  `min-width: 0`, raíles con ancho propio y scroll solo vertical.
  Ventana por defecto 1180×800, mínimo 980×640.

## Checklist: funcionalidad antigua → dónde vive ahora

| Antes | Ahora |
|---|---|
| Estado de conexión y fase | Navegación lateral (siempre visible) + cola/fase en la barra de título |
| Modo no soportado | Banda de error en Partida, Aplicar desactivado |
| Selección manual | Barra fina en Partida |
| Recomendación, fuente, parche, muestra | Cabecera de Partida (insignia + winrate) |
| Contraste de la otra fuente | Plegable «Fuente y contraste» en Partida |
| Runas / hechizos / habilidades | Tarjeta de build, dos filas de runas; nivel a nivel plegado |
| Objetos | Inicio + orden de compra numerado + situacionales |
| Aplicar / variantes / auto-aplicar | Cabecera (aplica la variante seleccionada) / selector sobre la build / casilla en cabecera y Ajustes |
| Counters débil/fuerte, destacado de línea | Raíl derecho de Partida |
| Sinergias | Plegable en el raíl derecho |
| Draft: baneos, ranking, composición | Tarjeta Draft del raíl; ranking y composiciones plegados |
| Build situacional con motivos | Variante «Contra este equipo» del selector (v0.8), recomendada con motivo cuando el draft la justifica |
| Mayor winrate (v0.8) | Variante del selector solo con muestra local suficiente; si no, nota en «Fuente y contraste» |
| Meta / tier list (v0.9) | Tarjeta Meta en Progreso, pool con ★, aviso solo al cambiar de parche |
| Pro (v0.9) | Tarjeta «Pro · tu pool» en Progreso + variante Pro del selector solo con build reciente y completa; credenciales en Ajustes |
| Perfil personal | «Tú con este campeón» en Partida |
| Sesión, gráfica LP, panel de pool, postpartida | Progreso |
| Análisis postpartida profundo (v0.12) | Tarjeta en Progreso con selector de últimas 5, gráfica de oro y detalle plegado |
| Ajustes Riot (clave, plataforma, Riot ID) | Ajustes |
| Colector y pool editable | Ajustes |
| Colector automático y cobertura (v0.10) | Ajustes → Colector local: casilla + estado discreto (última/próxima tanda) y panel de cobertura con barras n=50/n=500, parche anterior y estimación solo con ritmo observado |
| Actualización, bandeja y atajo (v0.11) | Banda discreta bajo la barra de título con enlace a la release y «Ahora no»; ajustes en Preferencias; icono de bandeja nativo de Slint (clic abre, menú Abrir/Salir); Ctrl+Alt+R muestra/oculta en Windows |
| Guardarraíl | Ajustes (configurar) + banda de aviso en Partida/Progreso |
| Matchup en detalle (v0.14) | Tarjeta «Tu línea» en el raíl, solo con rival visible; detalle plegado |
| Ruta de componentes (v0.14) | Plegable en la build + bloque «Componentes» en el item set aplicado |
| Hueco de composición (v0.14) | Una línea en la tarjeta Draft, con cobertura de tu pool |
| Plan de la semana (v0.15) | Tarjeta en Progreso: hechos con cifra y una recomendación; sin muestra dice qué falta |
| Notas de parche de tu pool (v0.15) | Tarjeta descartable en Progreso, solo al cambiar de parche |
| Tooltips de build (v0.15, rediseño v0.17) | Tarjeta opaca ≤340px anclada junto al icono, alto según contenido, recortada a los bordes; icono, pastilla de coste/enfriamiento, estadísticas y descripción completa; ocultado con retardo anti-parpadeo |
| Experimental off-meta (v0.16) | Variante del selector solo si una pieza rara rinde con muestra (OP.GG n≥1000 / bracket n≥50, pick <15 % o mitad que la principal); nunca recomendada; sin candidata, nota en «Fuente y contraste» |
| Huecos OP.GG + Challenger (v0.17) | Alternativas de 4.º/5.º objeto como candidatas Experimental (también en manual); variante Challenger si difiere y n≥100, nunca recomendada, página «… CH» |
| Coachless WPA (v0.18) | Candidatas Experimental por hueco con WPA ≥+0,5 y mejor que la principal del hueco, n≥1000 Emerald+, caché 24 h, atribución y enlace «Ver en Coachless»; ajuste en Preferencias activado por defecto; petición en segundo plano tras la recomendación |
| Responsive (v0.17) | <1120px el raíl pasa debajo de la build en el mismo scroll; cabecera sin solapes; nombres de build en es_ES con respaldo en inglés |
| Enlace OP.GG | Cabecera de Partida |
| Acerca de / atribuciones | Ajustes + diálogo |

## Qué se relegó y por qué

- **Sinergias, ranking de pool, composiciones, nivel a nivel y
  contraste**: detalle útil pero no decisivo en los segundos de la
  selección; plegados a un clic.
- **Textos explicativos** de auto-aplicar, guardarraíl y colector:
  resumidos a una línea junto a su control en Ajustes.
- **Picks enemigos visibles**: dentro de la tarjeta Draft, solo cuando
  hay selección; fuera de ella no aportaban.
