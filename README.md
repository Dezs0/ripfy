<img src="assets/ripfy-256.png" width="96" alt="Ripfy">

# Ripfy

Cliente de Spotify ultraligero para Windows, en Rust (librespot). Sin colores, sin animaciones, sin letras.

Requiere **Spotify Premium** (Spotify solo permite reproducir desde clientes de terceros con Premium).

## Instalar
1. Descarga `Ripfy-Setup-x.y.z.exe` desde [Releases](../../releases/latest) y ábrelo. No pide permisos de administrador: se instala en tu usuario y crea accesos directos en el escritorio y el menú Inicio.
   (Si Windows SmartScreen avisa, pulsa "Más información" → "Ejecutar de todas formas": el programa no está firmado.)
2. La primera vez se abre el navegador para iniciar sesión en Spotify. Acepta y vuelve a Ripfy. La sesión queda guardada.
3. Para desinstalar: Configuración → Aplicaciones → Ripfy.

También hay un `ripfy.exe` suelto (portable) en cada release.

## Si no suena: motor oficial (Soloist)
Desde fines de 2025 Spotify niega las claves de audio a librespot en muchas cuentas (ver [librespot#1649](https://github.com/librespot-org/librespot/issues/1649)). En ese caso Ripfy usa **Spotify Soloist**, el reproductor oficial de Spotify:
1. Ripfy abre la ventana "Motor oficial de Spotify" (también desde el menú de la bandeja).
2. Crea tu clave en https://developer.spotify.com/dashboard/soloist (requiere Premium) y pégala ahí. Se guarda solo en tu PC.
3. Ripfy descarga Soloist desde los servidores de Spotify y lo arranca oculto.
4. Solo la primera vez: en la app de Spotify (celular en el mismo wifi o PC) elige el dispositivo "Ripfy".

Soloist caduca cada 90 días; Ripfy lo vuelve a descargar solo. Usa más RAM que librespot.

## Uso
- La primera vez, un tutorial de 4 pasos te guía: iniciar sesión, clave del reproductor oficial, emparejar y listo. Se puede volver a abrir desde el menú de la bandeja.
- Doble clic (o Enter) en una lista o álbum para abrirlo; en una canción para reproducirla. Retroceso o "< Atrás" para volver.
- Escribe arriba y pulsa Enter para buscar canciones.
- Espacio pausa (con la lista seleccionada). Botones abajo: anterior, play/pausa, siguiente, -10 s, +10 s, aleatorio, repetir, portada y volumen.
- **Teclas multimedia del teclado** (play/pausa, siguiente, anterior) funcionan aunque estés dentro de un juego.
- "Portada" descarga la imagen solo al pulsarlo y la abre en el visor de Windows.
- Modo oscuro: sigue a Windows; botón "Tema" o menú de la bandeja.
- La X manda Ripfy a la bandeja (se puede cambiar en el menú de la bandeja).
- Opcional: mostrar en Discord lo que escuchas (menú de la bandeja).
- Si algo falla, el error aparece en pantalla y queda en `%APPDATA%\ripfy\ripfy.log`.

## Qué hace para gastar poco
- Ventana Win32 nativa con los controles del propio Windows: sin GPU, sin colores propios, sin animaciones.
  Solo se actualiza al pulsar algo o al cambiar la canción, y 1 vez por segundo mientras suena (para el reloj). En pausa, 0% CPU. ~20 MB de RAM.
- Audio a 320 kbps (Ogg Vorbis, salida en coma flotante por WASAPI, la máxima calidad que Spotify da a clientes externos), sin normalización ni efectos.
- Sin caché de audio en disco, sin imágenes, sin letras, sin telemetría propia.
- 2 hilos de red + 1 de audio. Compilado con optimización para Haswell (i7 4ª gen).

## Compilar (desde macOS para Windows)
```
brew install mingw-w64
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
```
El `.exe` queda en `target/x86_64-pc-windows-gnu/release/ripfy.exe`.
Instalador: `brew install makensis` y `cd installer && LC_ALL=en_US.UTF-8 makensis ripfy.nsi` (sale en `target/`).
