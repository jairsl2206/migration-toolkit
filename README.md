# OneDrive → iCloud Migration Toolkit

Herramientas para migrar archivos de OneDrive a iCloud Drive, archivo por archivo, sin saturar el disco local.

## Estructura del proyecto

```
~/migration/
├── migration-engine/            # Motor de migración en Rust (CLI + GUI)
│   ├── Cargo.toml
│   ├── src/
│   │   ├── main.rs              # CLI con clap
│   │   ├── migrator.rs          # Core engine
│   │   ├── gui.rs               # GUI nativa (egui/eframe)
│   │   ├── sysutil.rs           # Detección cloud-only, espacio en disco
│   │   ├── filelist.rs          # Generación de listas de archivos
│   │   ├── config.rs            # Persistencia de config
│   │   └── error.rs             # Tipos de error
│   └── mig                      # Binario compilado
├── fputil/                      # Utilidad CLI en Swift (macOS File Provider)
│   ├── Package.swift
│   ├── Sources/main.swift
│   └── fputil                   # Binario compilado
├── migrar.sh                    # Script de migración secuencial (zsh)
├── migrar2.sh                   # Script de migración paralela (bash)
├── filelist.txt                 # Lista de archivos a procesar (autogenerado)
├── skip.txt                     # Patrones de exclusión
├── migracion.log                # Log de progreso (autogenerado)
└── README.md                    # Documentación
```

---

## `mig` — Migration Engine (Rust)

Motor principal de migración multiplataforma con CLI y GUI nativa.

### Instalación

```bash
cd ~/migration/migration-engine
cargo build --release
# El binario queda en target/release/mig
```

Para compilar sin GUI (solo CLI):

```bash
cargo build --release --no-default-features
```

### Comandos CLI

```
mig migrate    Ejecutar la migración (copia archivos de origen a destino)
mig filelist   Generar lista de archivos sin copiar
mig status     Mostrar progreso desde el log
mig fpstatus   Verificar estado de File Providers (macOS)
mig materialize  Forzar materialización de archivos cloud-only
mig verify     Verificar integridad con SHA256
mig gui        Iniciar interfaz gráfica
```

### `mig migrate` — Migración

```bash
# Migración completa con defaults
mig migrate

# Con paths personalizados
mig migrate -s ~/OneDrive -d ~/iCloud/Migration -L myfiles.txt

# Dry run (sin copiar)
mig migrate -n

# Con verificación SHA256 post-copia
mig migrate --verify-sha256

# Paralelo (4 workers)
mig migrate -j 4

# Con archivo de exclusiones
mig migrate -X skip.txt

# Reanudable (usa el log para saltar archivos ya copiados)
mig migrate -r 5
```

### `mig gui` — Interfaz gráfica

GUI nativa con pipeline de 3 pasos:

1. **Scan** — Genera la lista de archivos a migrar
2. **Compare** — Compara origen vs destino (detecta archivos faltantes o diferentes)
3. **Migrate** — Ejecuta la copia con progreso en tiempo real, cancelable

### Características del engine

| Funcionalidad | Descripción |
|---------------|-------------|
| Cloud-only detection | Detecta archivos dataless y los materializa antes de copiar (macOS) |
| SHA256 verification | Verifica integridad de cada archivo copiado |
| Parallel migration | Copia concurrente con `-j N` workers |
| Disk space monitoring | Pausa si el espacio libre baja del umbral configurable |
| Auto-retry | Reintentos con backoff y re-materialización entre intentos |
| Resume/Idempotent | Salta archivos ya registrados en el log |
| Skip patterns | Excluye archivos/directorios por patrón (glob) |
| Dry run | Previsualiza sin modificar el sistema de archivos |
| Config persistence | Guarda configuración en `~/.config/mig/config.json` |
| Cancel/Abort | Soporte de cancelación desde GUI |

---

## `migrar.sh` — Script de migración secuencial (zsh)

Script que copia archivos de OneDrive a iCloud Drive, uno por uno.

### Características

- **Copia uno por uno** — no satura el disco (diseñado para nubes > capacidad local)
- **NO borra** archivos originales de OneDrive
- **Ordena por tamaño** — archivos más pequeños primero
- **Reanudable** — si se interrumpe, al relanzar continúa donde quedó
- **Monitorea espacio** — pausa si el disco baja de 1 GB libre
- **Retry automático** — hasta 3 intentos por archivo
- **Exclusiones** — ignora carpetas de dependencias (node_modules, venv, __pycache__, etc.)

### Uso

```bash
./migrar.sh               # Ejecutar migración
./migrar.sh --dry-run     # Vista previa (sin copiar)
./migrar.sh --resume      # Continuar tras interrupción
```

---

## `migrar2.sh` — Script de migración paralela (bash)

Versión paralela con workers configurables.

```bash
./migrar2.sh -j 4 -s ~/OneDrive -d ~/iCloud/Migracion --dry-run
```

---

## `fputil` — File Provider CLI Utility (Swift)

CLI en Swift que interactúa con los File Providers de macOS (iCloud Drive, OneDrive).

### Uso

```
fputil materialize <path>    Fuerza la descarga de un archivo desde la nube
fputil evict <path>          Elimina la copia local, conserva el archivo en la nube
fputil status <path>         Muestra el estado (materialized | dataless)
```

### Comandos

| Comando | Descripción | Implementación |
|---------|-------------|----------------|
| `materialize` | Descarga el contenido de un archivo cloud-only al disco local | `cat <path> > /dev/null` con timeout de 120s |
| `evict` | Elimina copia local, conserva en nube | `brctl evict <path>` (roto en macOS 26 beta) |
| `status` | Indica si el archivo tiene datos locales o solo en nube | Verifica xattr `com.apple.fileprovider.dataless_item` |

### Compilar

```bash
cd ~/migration/fputil
swift build -c release
cp .build/release/fputil .
```

---

## Limitaciones encontradas (macOS 26.5.1 / 26 beta)

### APIs investigadas y su estado

| API | Propósito | Estado en macOS 26 |
|-----|-----------|-------------------|
| `NSFileProviderManager.domains()` | Listar dominios registrados | Restringido: solo desde extensión del propio proveedor |
| `NSFileProviderManager.getIdentifierForUserVisibleFile(at:)` | URL → Item Identifier | Restringido: solo dentro del dominio del caller |
| `manager.evictItem(identifier:)` | Borrar copia local | Restringido: solo desde extensión del proveedor |
| `manager.requestDownloadForItem(withIdentifier:)` | Forzar descarga | Restringido: solo desde extensión del proveedor |
| `brctl evict <path>` | Eliminar copia local de iCloud | **ROTO** — crash `NSInvalidArgumentException` en macOS 26.5.1 |
| `brctl download <path>` | Descargar copia local | No funciona con OneDrive, solo iCloud |
| `fileproviderctl evict` | Subcomando de eviction | **No expuesto** como CLI público |
| `fileproviderctl materialize` | Subcomando de materialización | **No expuesto** como CLI público |
| `cat <path> > /dev/null` | Forzar lectura/materialización | **Funciona** (con timeout si File Provider no responde) |
| `cp` directo | Copia con materialización implícita | **Funciona** (mismo timeout que cat) |

### El bug de `brctl evict`

En macOS 26.5.1 (Build 25F80), `brctl evict` crashea con:

```
NSInvalidArgumentException: attempt to insert nil object from objects[0]
__BREvictItemAtURL_block_invoke.27
```

Este es un bug del sistema operativo. El crash ocurre al intentar crear un array con un objeto nil en la implementación interna de CloudDocs.

**Workaround:** Usar Finder → clic derecho → "Eliminar descarga" (funciona correctamente).
O activar "Optimizar almacenamiento del Mac" en Preferencias → iCloud → iCloud Drive, que libera espacio automáticamente.

### File Provider de OneDrive inestable

En pruebas, el File Provider de OneDrive dejó de responder (todos los `cat`/`cp` resultaron en timeout). Esto es un problema del cliente de OneDrive, no de las herramientas. Para migrar exitosamente, OneDrive debe estar funcionando correctamente.

---

## Arquitectura de File Provider en macOS

Documentación de referencia para futuros desarrollos:

### Proveedores registrados

El sistema mantiene múltiples File Providers. En este Mac:

1. **iCloud Drive** — `com.apple.CloudDocs.iCloudDriveFileProvider`
   - Raíces: `~/Library/Mobile Documents`, `~/Desktop`, `~/Documents`
   - Versión FP: 4018.120.24

2. **OneDrive** — `com.microsoft.OneDrive-mac.FileProvider`
   - Extensión: `/Applications/OneDrive.app/Contents/PlugIns/OneDrive File Provider.appex`
   - Raíz: `~/Library/CloudStorage/OneDrive-InstitutoPolitecnicoNacional`

### Flujo de materialización/eviction

```
ARCHIVO DATALESS (solo nube)
  │
  ├── Lectura (cat, cp, rsync mmap)
  │   └── File Provider descarga contenido ← PUEDE FALLAR CON TIMEOUT
  │
  └── Archivo se vuelve MATERIALIZED (datos locales + nube)
      │
      ├── Escritura → File Provider sube cambios a la nube
      │
      └── Eviction (brctl evict, Finder "Remove Download")
          └── Datos locales se borran, archivo vuelve a DATALESS
```

### APIs internas (no expuestas al público)

El binario `fileproviderctl` contiene código para estas operaciones pero no las expone como subcomandos CLI:

```
- evictItemAtURL:evenIfEnumeratingFP:andClearACLForConsumer:evictionReason:completionHandler:
- materializeURL:completionHandler:
- evictItemWithIdentifier:completionHandler:
```

Estos son métodos de clases internas (`FPDDomain`, `FPItem`) accesibles solo desde procesos con privilegios elevados o desde dentro del sistema.

---

## Roadmap para versión futura

- [ ] Implementar `fputil evict` usando `FPService` XPC directo (evitando `brctl`)
- [ ] Investigar `FPDisconnectDomain` + reconexión como workaround
- [ ] Añadir `fputil materialize` con reintentos y backoff exponencial
- [ ] Soporte para verificación de integridad post-copia (SHA256)
- [ ] Empaquetar como `.pkg` o `brew formula`
