# Firma de código con SignPath

Estado: el workflow de release ya sabe firmar, pero **la firma no está
activa todavía**. Hasta que el dueño complete el alta en SignPath
Foundation y cree las variables/secreto de GitHub descritos abajo, cada
release se publica **sin firmar**, y tanto el log del workflow como las
notas de la release lo dicen explícitamente. No hay que tocar código
para activarla: solo cuentas y configuración.

Cómo funciona cuando esté activa: al empujar una etiqueta `vX.Y.Z`,
`.github/workflows/release.yml` compila en un runner de GitHub, sube el
`rift-companion.exe` sin firmar como artefacto de GitHub Actions, envía
la solicitud de firma a SignPath con la acción oficial
`signpath/github-action-submit-signing-request@v3`, espera la
aprobación manual, descarga el ejecutable firmado, comprueba que su
firma Authenticode es válida y empaqueta **ese** ejecutable en
`rift-companion-windows.zip`. Si la firma está configurada y algo
falla (sin aprobación en una hora, firma no válida, falta el
ejecutable firmado), el workflow falla sin publicar nada: nunca cae en
silencio a publicar sin firmar.

## Requisitos de SignPath Foundation

La firma gratuita para código abierto la da
[SignPath Foundation](https://signpath.org). Antes de solicitarla, el
proyecto debe cumplir, y seguir cumpliendo:

- Licencia aprobada por la OSI sin doble licencia comercial (aquí:
  MIT, ver `LICENSE`) y sin componentes propietarios, salvo librerías
  del sistema.
- Proyecto mantenido activamente y **ya publicado** en la forma que se
  va a firmar (las releases de GitHub con el zip y el `.exe` cumplen
  esto; no hace falta firmar una primera release para pedirlo).
- Funcionalidad documentada en la página de descarga (el README).
- Nada de malware ni programas potencialmente no deseados.
- **MFA activado** en GitHub y en SignPath para todas las personas del
  equipo que participen.
- Roles explícitos de autores, revisores y aprobadores, y revisión del
  equipo para contribuciones de quien no sea committer. Están
  declarados en la sección «Code signing policy» del README; si el
  equipo cambia, actualízala antes de seguir firmando.
- Compilación automatizada y verificable desde el código público: el
  workflow de release en runners alojados por GitHub. Solo se firman
  binarios construidos desde este repositorio.

## Pasos del dueño

### 1. MFA en todas partes

Activa la autenticación en dos pasos en tu cuenta de GitHub y en la de
SignPath (cuando la crees). Es un requisito de la fundación, no una
recomendación.

### 2. Solicitar el alta

Rellena la solicitud en <https://signpath.org/apply> con, entre lo que
pida el formulario:

- Repositorio: <https://github.com/fmanso/rift-companion>
- Página de descargas: las releases de GitHub del mismo repo.
- Licencia: MIT.
- Política de firma: la sección «Code signing policy» del README
  (<https://github.com/fmanso/rift-companion#code-signing-policy>).
- Qué se firma: un único ejecutable de Windows,
  `rift-companion.exe`, construido por GitHub Actions y distribuido en
  `rift-companion-windows.zip`.

La revisión es manual y puede pedir cambios en el repo o en la
política; sigue lo que te pidan. Hasta que la aprueben, las releases
siguen saliendo sin firmar y no hay nada más que hacer en el repo.

### 3. Instalar la SignPath GitHub App

Instala la **SignPath GitHub App** y dale acceso a este repositorio
(solo a este, si la instalación lo permite). SignPath la necesita para
evaluar el origen de la compilación: que el artefacto lo construyó de
verdad un workflow de este repo, en un runner de GitHub.

### 4. Organización, proyecto, política y configuración de artefacto

En SignPath (la fundación puede crear parte de esto durante el alta;
crea lo que falte y confirma el resto):

1. **Organización**: anota su ID; será `SIGNPATH_ORGANIZATION_ID`.
2. Añade a la organización el *Trusted Build System* predefinido
   **GitHub.com** y vincúlalo al proyecto.
3. **Proyecto**: slug sugerido `rift-companion`; será
   `SIGNPATH_PROJECT_SLUG`.
4. **Política de firma** (*signing policy*): slug sugerido
   `release-signing`; será `SIGNPATH_SIGNING_POLICY_SLUG`. Debe usar
   el certificado de SignPath Foundation y exigir **aprobación manual**
   de cada solicitud (es la política de la fundación: cada release la
   aprueba una persona, no el CI).
5. **Configuración de artefacto**: crea una y márcala como la
   **por defecto** del proyecto (el workflow no pasa
   `artifact-configuration-slug`, así que se usa la por defecto; por
   eso no hay variable `SIGNPATH_ARTIFACT_CONFIGURATION_SLUG`).

   La configuración debe ser de tipo **zip-file** conteniendo el
   ejecutable en la raíz, porque `actions/upload-artifact` empaqueta
   el `.exe` en un zip antes de enviarlo a firmar. XML exacto:

   ```xml
   <artifact-configuration xmlns="http://signpath.io/artifact-configuration/v1">
     <zip-file>
       <pe-file path="rift-companion.exe">
         <authenticode-sign/>
       </pe-file>
     </zip-file>
   </artifact-configuration>
   ```

   Solo se firma `rift-companion.exe`; el README y la LICENSE del zip
   de la release no son ejecutables y no se firman. Si algún día el
   ejecutable cambia de nombre, hay que actualizar este XML y el
   workflow a la vez.

### 5. Usuario CI y token

Crea en SignPath un usuario dedicado al CI (no tu usuario personal)
con permiso de **submitter** solo en este proyecto y esta política de
firma, sin permiso de aprobador: el CI envía la solicitud y una
persona la aprueba, nunca la misma identidad. Genera su **API token**;
será el secreto de GitHub. El token no va en el repo, ni en un issue,
ni en el chat: solo en el secreto del paso siguiente.

### 6. Secreto y variables en GitHub

En el repo, *Settings → Secrets and variables → Actions*:

- En **Secrets**, crea `SIGNPATH_API_TOKEN` con el token del usuario
  CI.
- En **Variables**, crea las tres:
  - `SIGNPATH_ORGANIZATION_ID` — el ID de la organización.
  - `SIGNPATH_PROJECT_SLUG` — p. ej. `rift-companion`.
  - `SIGNPATH_SIGNING_POLICY_SLUG` — p. ej. `release-signing`.

Crea las cuatro cosas a la vez y antes de etiquetar una release: el
workflow decide firmar mirando las tres variables, así que si están
puestas pero falta el secreto (o el token no vale), la release falla
en el paso de firma en vez de salir sin firmar. Es intencionado.

### 7. Primera release firmada

Etiqueta una versión real (un parche sirve) y vigila el workflow:

1. Compila, sube el `.exe` sin firmar como artefacto y envía la
   solicitud a SignPath.
2. El aprobador recibe el aviso de SignPath: revisa que la solicitud
   viene de este repositorio, de la etiqueta esperada y del artefacto
   `rift-companion.exe`, y **aprueba**. El workflow espera hasta una
   hora; si nadie aprueba, falla sin publicar.
3. El workflow descarga el ejecutable firmado, verifica su firma
   Authenticode y empaqueta el zip. Las notas de la release incluyen
   la atribución obligatoria y el enlace a la política de firma.
4. Comprueba el resultado: descarga el zip de la release,
   descomprime y mira las propiedades de `rift-companion.exe` →
   *Firmas digitales*: el firmante debe ser SignPath Foundation.

Ojo: firmar no elimina de golpe el aviso de SmartScreen; la reputación
se acumula con descargas. Lo que sí da la firma es identidad
verificable del binario y que Windows lo reconozca como firmado por la
fundación.

## Cada release, una vez activa

El flujo no cambia para quien etiqueta: subir versión, etiquetar,
empujar. Lo único nuevo es aprobar la solicitud en SignPath cuando
llegue el aviso, dentro de la hora de espera del workflow. Si se
rechaza o caduca la espera, no se publica nada: corrige lo que sea y
vuelve a ejecutar el workflow de la etiqueta (si la release aún no se
creó) o publica una versión parche nueva. No muevas una etiqueta ya
publicada.

## Desactivar o rotar

- **Desactivar**: borra las tres variables `SIGNPATH_*` en GitHub. La
  siguiente release saldrá sin firmar y lo dirá en el log y en las
  notas. No es lo recomendado una vez activa la firma.
- **Rotar el token**: crea un token nuevo para el usuario CI,
  actualiza el secreto `SIGNPATH_API_TOKEN` y revoca el token viejo en
  SignPath.

## Referencias

- Integración con GitHub Actions:
  <https://docs.signpath.io/trusted-build-systems/github>
- Configuraciones de artefacto:
  <https://docs.signpath.io/artifact-configuration/examples>
- SignPath Foundation: <https://signpath.org>
