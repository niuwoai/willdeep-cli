# WillDeep

**Un Runtime que lleva las tareas de programación autónoma hasta el final.**

[English](README.md) · [简体中文](README.zh-CN.md) · [日本語](README.ja.md) · [Español](README.es.md)

[![CI](https://github.com/niuwoai/willdeep-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/niuwoai/willdeep-rs/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/niuwoai/willdeep-rs)](https://github.com/niuwoai/willdeep-rs/releases/latest)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

WillDeep ejecuta tareas largas de programación sobre un Runtime local. La TUI, el cliente Web y el relay móvil comparten sesiones, aprobaciones y estado. Si cierras la terminal o desconectas el navegador, el Runtime puede continuar.

## Lo importante

### El Runtime vive más que el cliente

```text
TUI ───────┐
Web ───────┼──> Runtime Daemon ──> Herramientas del agente ──> Verificación y auditoría
Relay móvil┘             │
                         └── continúa después de la desconexión
```

Puedes iniciar una tarea en la terminal, aprobarla desde el móvil y revisarla en el navegador. El Runtime controla la ejecución, la cancelación, la recuperación y las evidencias.

### Resultados prácticos en tareas de código

Nuestros snapshots internos sitúan a WillDeep en el mismo rango práctico que Claude Code y Codex en corrección y tiempo transcurrido. Las cifras proceden de snapshots distintos, así que indicamos el tamaño de cada muestra en lugar de presentarlas como una clasificación pública única.

| Snapshot | Corrección | Alcance |
|---|---:|---|
| WillDeep | 23 / 30, 76.7% | Snapshot interno de 30 tareas |
| Claude Code | 24 / 30, 80.0% | Snapshot interno de 30 tareas |
| Claude Code | 18 / 24, 75.0% | Snapshot interno de 24 tareas |
| Codex | Incluido en el material comparativo | Los nombres y tiempos exactos quedan en cada informe |

Los tiempos registrados son comparables en estos snapshots. Esto orienta la ingeniería y no afirma una clasificación universal. Consulta [evaluación de modelos](docs/MODEL_EVAL.md) para las tareas y los informes.

### Delegación de subagentes más fuerte

WillDeep trata la delegación como una operación del Runtime con un paquete de tarea, una lista de archivos y un verificador. El agente principal elige una responsabilidad acotada y el host valida el resultado.

```toml
[external_agents]
claude = "auto"
codex = "auto"
agy = "auto"
```

Con `auto`, el trabajo acotado adecuado prioriza `spawn_agent(executor=...)`. En el compositor, `@agy`, `@codex`, `@claude` y `@external:<name>` seleccionan el ejecutor de la solicitud actual. El lanzamiento directo por Shell se rechaza para impedir que se salten la intención de la solicitud, el staging temporal, los límites de archivos, la verificación del host y la auditoría.

Usa `ask` cuando cada solicitud deba nombrar el ejecutor y `off` para desactivarlo. Las negaciones, los ejemplos, las condiciones y los nombres desconocidos no autorizan una delegación.

Consulta [agentes externos](docs/EXTERNAL_AGENTS.md) y [subagentes](docs/SUBAGENTS.md).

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
