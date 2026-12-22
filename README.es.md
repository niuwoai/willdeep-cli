# WillDeep

**Un Runtime que lleva las tareas de programación autónoma hasta el final.**

[English](README.md) · [简体中文](README.zh-CN.md) · [日本語](README.ja.md) · [Español](README.es.md)

[![CI](https://github.com/niuwoai/willdeep-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/niuwoai/willdeep-rs/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/niuwoai/willdeep-rs)](https://github.com/niuwoai/willdeep-rs/releases/latest)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

WillDeep ejecuta tareas largas de programación sobre un Runtime local. La TUI, el cliente Web y el relay móvil comparten sesiones, aprobaciones y estado. Si cierras la terminal o desconectas el navegador, el Runtime puede continuar.

## Lo importante

### Delega tareas en Codex, Claude Code o AGY

Escribe `@` en la TUI o en el cliente web para elegir un agente. También puedes dejar que WillDeep divida la tarea y elija a quién asignar cada parte. El Runtime ejecuta la CLI elegida y devuelve su informe a la misma sesión. Si la CLI falla, WillDeep comunica el error sin recurrir a las herramientas internas para completar la tarea.

Instala las CLI en el equipo donde se ejecuta WillDeep e inicia sesión en las que quieras usar. Al elegir un agente en el menú `@`, se inserta una referencia como `@external:claude` en el borrador. También puedes escribir el nombre corto en la primera línea e incluir un archivo en el mismo mensaje. Prueba cualquiera de estos mensajes por separado.

- `@codex Revisa el último commit y señala posibles regresiones.`
- `@claude Revisa @file:"README.md" y corrige los enlaces relativos rotos.`
- `@agy Resume los tres últimos commits de Git e incluye el hash corto de cada uno.`

Cada CLI usa `ask` por defecto y requiere autorización explícita en cada solicitud. Con `auto`, WillDeep puede elegirla automáticamente. Con `off`, queda desactivada. Si prohíbes expresamente el uso de un agente en una solicitud, esa instrucción tiene prioridad.

**Usa AGY (Antigravity) solo en espacios de trabajo de confianza.** En las tareas habituales del proyecto, AGY aprueba automáticamente las solicitudes de las herramientas y se ejecuta sin el entorno aislado de WillDeep. Los comandos pueden acceder a archivos fuera del espacio de trabajo.

<details>
<summary>Activar la delegación automática y comprobar qué CLI se eligió</summary>

Instala los ejecutables fuera del espacio de trabajo y comprueba que estén en el `PATH` del equipo que ejecuta el Runtime. Configura cada agente en los ajustes o guarda esta configuración global y abre una sesión nueva.

```toml
[external_agents]
claude = "auto"
codex = "auto"
agy = "auto"
```

El campo `executor` de la llamada a `spawn_agent` identifica la CLI elegida. Revisa el informe, los cambios en los archivos y los resultados de las pruebas para comprobar qué se hizo. Consulta [agentes externos](docs/EXTERNAL_AGENTS.md) y [subagentes](docs/SUBAGENTS.md).

</details>

### El Runtime vive más que el cliente

```text
TUI ───────┐
Web ───────┼──> Runtime Daemon ──> Herramientas del agente ──> Verificación y auditoría
Relay móvil┘             │
                         └── continúa después de la desconexión
```

Puedes iniciar una tarea en la terminal, aprobarla desde el móvil y revisarla en el navegador. El Runtime controla la ejecución, la cancelación, la recuperación y las evidencias.

### Resultados en tareas de programación

<details>
<summary>Otras evaluaciones internas de 24 y 30 tareas</summary>

| Snapshot | Corrección | Alcance |
|---|---:|---|
| WillDeep | 23 / 30, 76.7% | Snapshot interno de 30 tareas |
| Claude Code | 24 / 30, 80.0% | Snapshot interno de 30 tareas |
| Claude Code | 18 / 24, 75.0% | Snapshot interno de 24 tareas |
| Codex | Incluido en el material comparativo | Los nombres y tiempos exactos quedan en cada informe |

</details>

La imagen recoge una evaluación anterior de **SWE-bench** con `deepseek/deepseek-flash`. WillDeep `v0.195.0-rc2` resolvió **46 de 60 tareas (76,7 %)** de `verified-60-v1` en **2 h 53 min** y generó un parche para el 100 % de las tareas. Claude Code `2.1.351` resolvió 43 de 60 (71,7 %) del mismo conjunto en 2 h 42 min.

[![Comparativa de SWE-bench con DeepSeek Flash. WillDeep y Claude Code ejecutaron 60 tareas cada uno. Codex y builtin ejecutaron 30 cada uno.](docs/media/swe-bench-deepseek-flash.webp)](docs/media/swe-bench-deepseek-flash.webp)

Codex y `builtin` resolvieron cada uno 23 de las 30 tareas de `verified-30-v1`. Compara los tiempos totales solo dentro del mismo conjunto de tareas. Cada agente puede contabilizar los turnos y los tokens de forma distinta. Consulta la [evaluación de modelos](docs/MODEL_EVAL.md) para ver las tareas, los pasos para reproducir las pruebas y los informes.

### Una TUI con ratón e imágenes

La TUI de Ratatui admite desplazamiento y clic con el ratón. Con [MuseTerm](https://github.com/niuwoai/MuseTerm), las sesiones de terminal pueden mostrar archivos de imagen adjuntos junto a la conversación. El mismo Runtime puede servir el cliente Web de React.

### Automatización de navegador controlada

Browser Use integrado es una integración CDP headless restringida para instalaciones configuradas en macOS y Linux. Ofrece acciones de página fijas, búsqueda de candidatos de imagen y descargas controladas. Las descargas tienen aprobación independiente y validan DNS público, redirecciones del mismo origen, MIME, formato, tamaño, píxeles y ruta del artifact.

No se conecta al perfil diario del navegador ni ofrece Computer Use de escritorio. El helper nativo de Computer Use de Xedit para macOS es un componente separado. Consulta [automatización del navegador](docs/BROWSER_AUTOMATION.md).

## Inicio en 30 segundos

```bash
npm install -g @niuwoai/willdeep@rc
willdeep --version
export SOMEIM_API_KEY=...
willdeep --workspace .
```

El mismo binario también puede iniciar Web o automatización JSON.

```bash
willdeep --web --workspace .
willdeep web
willdeep run --output json "Inspecciona el repositorio y resume los riesgos actuales"
```

## Documentación

- [Referencia CLI](docs/CLI_REFERENCE.md)
- [Guía TUI](docs/TUI_GUIDE.md)
- [Guía Web](docs/WEB_GUIDE.md)
- [Runtime Daemon](docs/RUNTIME_DAEMON.md)
- [Configuración](docs/CONFIGURATION.md)
- [Agentes externos](docs/EXTERNAL_AGENTS.md)
- [Automatización del navegador](docs/BROWSER_AUTOMATION.md)
- [Evaluación de modelos](docs/MODEL_EVAL.md)
- [Arquitectura](docs/ARCHITECTURE.md)

## Límites de seguridad

El modo Web es para un solo operador y no incluye autenticación de aplicación multiusuario. Los CLI externos usan sus propias cuentas y cuotas. El brief y los archivos seleccionados pueden enviarse al proveedor correspondiente. Lee la política de agentes externos antes de activar un ejecutor.

## Licencia

Apache License 2.0. El nombre y las marcas de WillDeep no están incluidos en la licencia del código fuente.
