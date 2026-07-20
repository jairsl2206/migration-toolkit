# Changelog

## [1.0.0] — 2026-07-19

### Added

- **migration-engine**: Motor de migración multiplataforma en Rust con CLI y GUI nativa
- **CLI** (`mig`): subcomandos `migrate`, `filelist`, `status`, `fpstatus`, `materialize`, `verify`, `gui`
- **GUI**: Pipeline de 3 pasos (Scan → Compare → Migrate) con progreso en tiempo real y cancelación
- **Parallel migration**: Copia concurrente con `-j N` workers
- **Cloud-only detection**: Detección y pre-materialización de archivos dataless (macOS)
- **SHA256 verification**: Verificación de integridad post-copia
- **Auto-retry**: Reintentos con re-materialización entre intentos
- **Disk space monitoring**: Pausa automática al alcanzar umbral configurable
- **Resume from log**: Salta archivos ya copiados (idempotente)
- **Skip patterns**: Exclusión de archivos/directorios por patrón glob
- **Config persistence**: Configuración guardada en `~/.config/mig/config.json`
- **84 unit tests** cubriendo sysutil, error, filelist, migrator, y CLI parsing

### Changed

- Versión de Rust engine sincronizada a `1.0.0`

### Existing

- `fputil`: Swift CLI para File Provider de macOS (materialize, evict, status)
- `migrar.sh`: Script de migración secuencial en zsh
- `migrar2.sh`: Script de migración paralela en bash
