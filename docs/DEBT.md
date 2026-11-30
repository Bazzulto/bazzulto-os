# Bazzulto OS — Deuda técnica

Solo lo pendiente. Lo implementado no se registra aquí; los documentos de
`docs/debts/` son históricos y este archivo manda cuando se contradicen.

**Actualizado:** 2026-11-28

---

## 1. Kernel

### 1.1 `mprotect`: límites

- Las regiones que `mprotect` parte nunca se vuelven a fusionar.
- La memoria que mapea el cargador ELF (segmentos del ejecutable principal)
  no es una región: `mprotect` solo cambia sus páginas ya presentes.
- Una página `PROT_NONE` se guarda como página solo-kernel; no está
  verificado cómo la trata la copia CoW de `fork`.
- SIGSEGV no se ofrece a un handler (ver 1.3), así que un programa no puede
  recuperarse de un acceso prohibido.

### 1.2 Control de trabajos: límites

- Solo se detiene el thread que toma la señal, no todo el grupo de threads.
- Un proceso bloqueado en un punto que no mira `has_actionable_signal`
  (escritura en pipe, futex, semáforos, colas de mensajes, sockets, FIFO) no
  se detiene hasta que despierta por otra causa.
- Un `nanosleep` detenido y continuado vuelve a dormir el tiempo completo, no
  el que faltaba.
- `poll` sin descriptores y con timeout termina antes de tiempo (devuelve 0)
  si llega una señal que se descarta, como SIGCONT a un trabajo que corre;
  `nanosleep` ya vuelve a dormir en ese caso.
- No hay grupos huérfanos: SIGTSTP/SIGTTIN/SIGTTOU detienen igual, y nadie
  recibe SIGHUP + SIGCONT cuando su grupo queda huérfano.
- Escribir en el terminal desde segundo plano nunca da SIGTTOU (no hay
  `TOSTOP`), y `tcsetpgrp` desde segundo plano tampoco.
- `tcsetpgrp`/`tcgetpgrp` ignoran el descriptor: hay un solo terminal, y es
  el terminal de control de la sesión que llamó a `tcsetpgrp` por última vez.

### 1.3 Señales

- El handler recibe solo `signum`: sin `SA_SIGINFO`, y `sa_mask` se ignora.
- SIGSEGV por fallo de página termina el proceso sin consultar el handler.
- Igual SIGSYS por una `svc` fuera de la página del vDSO, y SIGBUS, SIGILL o
  SIGTRAP por las demás excepciones síncronas de EL0 (PC o SP desalineado,
  instrucción indefinida, `brk`).
- `ppoll()` de musl pasa un `timespec` a la syscall 49, que espera
  milisegundos: solo `poll()` y `pause()` la llaman bien. `wordexp()` sigue
  ejecutando `/bin/sh`, que no existe.
- Un read de `/dev/tty` (el inode, no el descriptor del terminal) interrumpido
  por una señal devuelve 0 bytes en vez de `EINTR`; por eso tampoco se
  reinicia tras una detención (SIGTTIN incluido) y el programa ve fin de
  archivo.
- No hay `SA_RESTART`: una llamada interrumpida por un handler siempre
  devuelve `EINTR`; ahora también la lectura de un pipe.

### 1.4 Threads

- `exit()` del líder termina todo el grupo: `pthread_exit()` desde `main` mata
  a los demás threads.
- `fork()` / `exec()` desde un thread que no es el líder no están soportados.
- `clone` con `CLONE_VM` sin `CLONE_THREAD` (`vfork`, `posix_spawn`) copia el
  espacio de direcciones como `fork` y no suspende al padre (`CLONE_VFORK`):
  funciona porque musl reporta los errores del hijo por un pipe, pero el
  hijo no comparte memoria con el padre.
- `exit_group()` asume que no hay otro thread del grupo en otra CPU (no hay SMP).
- Futex: clave = dirección virtual sola, y `FUTEX_WAIT` ignora el timeout.
- Un thread nuevo hereda el estado FP/SIMD que hubiera en la CPU.
- `pthread_cancel` no interrumpe un thread bloqueado en una llamada: la `svc`
  está en el vDSO, fuera de `__cp_begin`..`__cp_end` de `__syscall_cp_asm`
  (y el handler tampoco recibe el contexto, ver 1.3).

### 1.5 `stat`

- Solo Btrfs guarda tiempos. tmpfs, FAT32, devfs y procfs informan 0 y
  `utimensat` sobre ellos no hace nada.
- Leer un archivo no actualiza `st_atime` (como `noatime`).
- `access()` ignora el modo pedido.
- Los syscalls `*at` solo aceptan `AT_FDCWD` o rutas absolutas.

### 1.6 Memoria

- `MAP_SHARED` respaldado por archivo se comporta como `MAP_PRIVATE`.
- `mmap_regions` es un `Vec` (búsqueda lineal, tope implícito).
- El allocator físico es first-fit.

### 1.7 Syscalls que faltan o están limitados

- No existe `sync`: `sync` hace `fsync` por montaje.
- `sendmsg`/`recvmsg` con `SCM_RIGHTS` está implementado para un solo `cmsg`
  y no tiene test.
- `chmod`/`chown` son no-op en FAT32, tmpfs de dispositivos y BAFS.
- El sticky bit de un directorio no restringe quién puede borrar en él.
- Las rutas se copian a un buffer de 512 bytes y los nombres de más de 255
  bytes se truncan sin error (`ENAMETOOLONG` no existe).
- El tiempo de CPU se cuenta por tick (10 ms). Las syscalls corren con las
  IRQ enmascaradas, así que un tick que vence dentro del kernel se cobra al
  volver a EL0, como tiempo de usuario: `sys` solo mide las esperas con IRQ
  habilitadas.
- `st_dev` sale de la dirección del volumen montado; no es estable entre
  arranques.

### 1.8 Resolución de rutas

`resolve_relative` ignora `..` (las llamadas al sistema normalizan la ruta
antes, pero el destino relativo de un symlink con `..` no se resuelve).

### 1.9 Pila de kernel

El kernel no es expropiable: solo se cambia de proceso en un tick tomado en
EL0 o cuando una syscall bloquea, así que una syscall larga retiene la CPU.

Quedan marcos grandes fuera de los caminos calientes: `btrfs_mount` (11,5 KiB)
llama a `read_superblock` (9,7 KiB), así que `mount` de un Btrfs usa más de
21 KiB de los 64 KiB; `sys_mq_receive` y `sys_mq_send` usan 3 y 2 KiB. Deberían
pasar sus buffers al heap.

---

## 2. Btrfs (`kernel/src/fs/btrfs`)

- El árbol de extents en disco no se mantiene: el espacio libre se recalcula
  al montar recorriendo los árboles vivos. Un `btrfs check` real lo rechazaría.
- El root tree se asume de una sola hoja (sin subvolúmenes).
- Borrar un archivo abierto lo elimina de inmediato; las lecturas posteriores
  por ese descriptor fallan.
- Cada lectura y escritura lista todos los extents del archivo (lineal en su
  número de extents).
- Los nodos nunca se fusionan al vaciarse, y el árbol no reduce su altura.
- `rename` son dos o tres transacciones (enlazar, desenlazar), no una.
- Toda operación hace commit del superbloque: no hay caché de escritura.
- El I/O se hace con el spinlock del volumen tomado.

---

## 3. Binary Permission Model

- El kernel marca toda petición como "con TTY": no hay auto-denegación para
  binarios lanzados sin terminal.
- La política guarda solo `allow`/`deny` por hash; no hay permisos por
  recurso (Tier 3), firma Ed25519 de binarios del sistema, `sys_request_cap`,
  `sys_powerbox_open`, `sys_restrict_self` ni re-prompt de contraseña.
- `kernel/src/permission/policy_store.rs` no se usa: la política vive en
  `permissiond` (`/system/config/policies/<hash>`).
- El hash cubre los segmentos `PT_LOAD` del binario, no sus bibliotecas
  dinámicas.

---

## 4. Servicios (`bzinit`)

- `restart = "always"` relanza sin espera ni tope: un servicio que muere al
  arrancar entra en bucle.
- No existen `bzlogd` (el log lo escribe `bzinit` directamente en
  `/data/logs/bazzulto.log` y solo registra arranques y salidas de servicios),
  `bztimed`, `bztty` (terminales virtuales) ni health checks.
- `bzctl` tiene `status` y `restart`; faltan `stop` (requiere un canal de
  control con `bzinit`) y `logs`.

---

## 5. Pantalla y teclado

- Tras hacer scroll, la primera fila de texto queda recortada (600 px no es
  múltiplo de la celda de 16 px).
- El eco del kernel en modo cooked (`^C`, teclas sin lector) va solo a la UART.
- stdout y stderr interactivos son pipes hacia `bzdisplayd`: un programa no
  puede distinguir "terminal" de "pipe" (`more` decide por el teclado).
  `tcgetattr` da `ENOTTY` en ellos, pero `ioctl(TIOCGWINSZ)` tiene éxito
  sobre cualquier descriptor, así que `isatty` de musl siempre es verdadero.
- La tasa de repetición de teclas no es configurable.

---

## 6. Shell (`sh`)

- Un pipeline en segundo plano (`a | b &`) aparece en `jobs` como Running
  aunque una etapa esté detenida, hasta que se detiene el proceso que lo
  dirige. Los comandos de una sustitución `$(...)` ignoran Ctrl-Z.
- Las acciones de `trap` corren después del comando en curso y antes de cada
  prompt, no mientras el shell espera una línea. `EXIT` no corre en la salida
  por error de `${x:?}`. Los subshells pierden los traps.
- `((` debe cerrar con `))` en la misma línea.
- `sh script` sin barra en el nombre falla (`.` solo busca en `PATH`); usar
  `sh ./script`.
- Una cadena entre comillas no puede ocupar varias líneas en el prompt
  interactivo.
- Un here-document grande sobre un `exec <<EOF` permanente deja un proceso
  auxiliar sin recoger.
- El autocompletado no expande `~`.
- `printf` no tiene `%b`.

---

## 7. Coreutils

- `find -newer/-mtime/-mmin` filtran por `st_mtime`, que solo Btrfs guarda
  (1.5).
- `sed`: sin etiquetas ni saltos (`b`, `t`), sin `c`, `l`, `=`, `r`, `w`.
- El matcher de regex elige la primera alternativa y la repetición más
  larga en cada paso (como Perl), no la coincidencia más larga de POSIX.
  Con referencias hacia atrás el tiempo puede ser exponencial.
- `tar`: escribe solo ustar: nombres de más de 255 bytes, destinos de symlink
  de más de 100 y archivos de 8 GiB o más no se archivan. Al leer entiende pax
  (`x`; `g` se ignora) pero no las cabeceras GNU `L`/`K`, que se saltan. Los
  hard links (tipo `1`) se saltan al extraer. Restaura modo y mtime, no dueño.
  Un symlink del archivo puede desviar la extracción de miembros posteriores
  fuera del directorio. Verificado contra bsdtar en el host; GNU tar no se
  probó.
- `stty` solo ofrece lo que el kernel implementa: `icanon`, `echo`, tamaño de
  ventana. El kernel no consulta `ECHO` (el modo canónico siempre hace eco y
  el raw nunca) ni tiene `ISIG`, `ICRNL`, `ONLCR` ni `c_cc`: las señales de
  `Ctrl-C`, `Ctrl-Z` y `Ctrl-\` y la conversión de `\r` existen solo en modo
  canónico (`drivers/tty.rs`).
- `xargs -I` no interpreta comillas.
- `cp -r` detecta copiar un directorio dentro de sí mismo solo comparando las
  rutas como texto (`cp -r a ./a/b` no se detecta).
- Los nombres, argumentos y destinos de symlink que no son UTF-8 viajan como
  texto: cada byte inválido es U+10FF00+byte (`kernel/src/fs/name_bytes.rs`)
  y vuelve a ser ese byte al salir. Un texto que contenga de verdad
  U+10FF80..U+10FFFF sale como bytes crudos. `tar` escribe esa forma de texto
  en el encabezado ustar.
- `diff` cae a "borrar todo, insertar todo" pasadas 1000 ediciones.
- `less`: muestra varios archivos concatenados (sin `:n`/`:p`), no resalta
  coincidencias ni tiene búsqueda hacia atrás con `?`; el texto que cabe en
  una pantalla se copia sin esperar (como `less -F`). Ctrl-C se ignora.
- `nl` no reconoce las secciones de página lógica (`\:`); `seq` no acepta
  `-f`; `du` no tiene `-x`, `-H`/`-L` ni `-c`.
- `su`: el hash de `shadow` es SHA-256 iterado con sal (`$5b$`), no un KDF
  lento estándar (yescrypt, bcrypt); no hay `passwd` para cambiarlo y las
  cuentas por defecto se generan a mano.

---

## 8. Editor (`edit`, M10)

- Sin resaltado de sintaxis: `bzdisplayd` solo entiende vídeo inverso,
  faltan los colores SGR 30–37.
- Edita byte a byte: con caracteres UTF-8 de varios bytes el cursor y las
  columnas se desalinean.
- Un Esc suelto se reconoce al llegar la tecla siguiente (la TTY no tiene
  `VMIN`/`VTIME` ni `poll`).
- Guardar sobre un enlace simbólico lo reemplaza por un archivo regular, y
  el archivo guardado pasa a ser de quien edita (es un temporal renombrado).
- Siempre termina el archivo en salto de línea. Sin deshacer, sin
  `SIGWINCH`.

## 9. Bazzulto Standard Library (BSL 1.0)

- `bazzulto_system::raw` (provisional) son funciones seguras que reciben
  punteros crudos: el llamador responde por su validez como si fueran
  `unsafe`. Volverlas `unsafe fn` obliga a tocar los ~700 usos de
  `userspace/`.
- Como la clave del futex es la dirección virtual sola (1.4), todo despertar
  de la BSL despierta a todos los que esperan en esa palabra. El
  `CLONE_CHILD_CLEARTID` del kernel despierta a uno solo: si ese despertar
  va a un proceso que espera en la misma dirección, `JoinHandle::join` puede
  quedarse esperando.
- Las pilas de `Thread::spawn` no tienen página de guarda, y un hilo que no
  se une (`join`) deja su pila mapeada. Un pánico en un hilo corre el
  handler del programa.
- `Surface` (Bazzulto.Display) es provisional: no hay protocolo para
  entregarla a `bzdisplayd`.
- `Console::read_char` descarta los bytes que siguen a una secuencia UTF-8
  mal formada.
- `DateTime` no representa instantes anteriores a 1970.
- `getmounts` recorta cada cadena a 255 bytes en el kernel.

## 10. Hitos del roadmap sin empezar

- **M12** boot splash y fuentes configurables.
- **M13** BSL 1.0: falta que `uname` informe `1.0` como release (13.5, es
  un cambio del kernel) y la etiqueta `v0.9.1-bsl-freeze`.
- **M14/M15** `docs/release/v1.0.md`, instrucciones de VirtualBox. La ISO
  arranca en QEMU y pasa la suite (`make test-iso`), pero necesita `disk.img`
  y `disk2.img` adjuntos: no incluye el sistema de archivos raíz.
- De **M8** quedan las partes de terminal: scrollback, colores automáticos
  para stderr, `tput`.

## 11. Fuera de alcance

Red (VirtIO-net, TCP/IP, sockets `AF_INET`), SMP, compilador en el sistema,
BAFS como filesystem por defecto.
