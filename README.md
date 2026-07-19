# OneDrive → iCloud Migration Toolkit

Herramientas para migrar archivos de OneDrive a iCloud Drive, archivo por archivo, sin saturar el disco local.

## Estructura del proyecto

```
~/migration/
├── fputil/                      # Utilidad CLI en Swift
│   ├── Package.swift
│   ├── Sources/main.swift
│   └── fputil                   # Binario compilado
├── migrar.sh                    # Script de migración
├── filelist.txt                 # Lista de archivos a procesar (autogenerado)
├── migracion.log                # Log de progreso (autogenerado)
└── README.md                    # Documentación
```

## `fputil` — File Provider CLI Utility

CLI escrita en Swift que interactúa con los File Providers de macOS (iCloud Drive, OneDrive, etc.)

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

## `migrar.sh` — Script de migración

Script bash que copia todos los archivos de OneDrive a iCloud Drive, uno por uno.

### Características

- **Copia uno por uno** — no satura el disco (diseñado para nubes > capacidad local)
- **NO borra** archivos originales de OneDrive
- **Ordena por tamaño** — archivos más pequeños primero (prueba el mecanismo antes de los pesados)
- **Reanudable** — si se interrumpe, al relanzar continúa donde quedó
- **Monitorea espacio** — pausa si el disco baja de 1 GB libre
- **Retry automático** — hasta 3 intentos por archivo
- **Exclusiones** — ignora carpetas de dependencias (node_modules, venv, __pycache__, etc.)

### Uso

```bash
# Vista previa (sin copiar)
./migrar.sh --dry-run

# Ejecutar migración real
./migrar.sh

# Continuar tras interrupción (por defecto)
./migrar.sh --resume
```

### Flujo por archivo

```
1. Verifica que no esté ya copiado (log)
2. Crea estructura de directorios en destino
3. cp $onedrive_path $icloud_path
4. Compara tamaños (origen == destino)
5. Registra en migracion.log:  OK <ruta>
6. Cada 10 archivos: verifica espacio libre en disco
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
