# Ripfy

Cliente de Spotify ultraligero para Windows, en Rust (librespot). Sin colores, sin animaciones, sin letras.

Requiere **Spotify Premium** (Spotify solo permite reproducir desde clientes de terceros con Premium).

## Uso
1. Descarga `ripfy.exe` desde [Releases](../../releases/latest), cópialo a cualquier carpeta del PC y ábrelo (doble clic o desde la terminal).
2. La primera vez se abre el navegador para iniciar sesión en Spotify. Acepta y vuelve a la ventana.
   La sesión queda guardada en `%APPDATA%\ripfy` y no vuelve a pedir login.
3. Para cerrar sesión: `ripfy.exe --logout`.

## Teclas
| Tecla | Acción |
|---|---|
| ↑ ↓ / j k, RePág/AvPág, Inicio/Fin | moverse |
| Enter / → | abrir lista o álbum, reproducir canción |
| Esc / Retroceso / ← | volver |
| / o b | buscar (Enter busca, Esc cancela) |
| Espacio | pausa / continuar |
| n / p | siguiente / anterior |
| , / . | -10 s / +10 s |
| + / - | volumen |
| s | aleatorio |
| r | repetir: no → todo → una |
| c | portada (se descarga solo al pulsar y se abre en el visor de Windows) |
| R | recargar biblioteca |
| q | salir |

## Qué hace para gastar poco
- Interfaz de texto en la consola, sin colores ni animaciones. Solo redibuja al pulsar una tecla,
  cuando cambia la canción, o 1 vez por segundo mientras suena (para el reloj). En pausa, 0% CPU.
- Audio a 320 kbps (Ogg Vorbis, la máxima calidad que Spotify da a clientes externos), sin normalización ni efectos.
- Sin caché de audio en disco, sin imágenes, sin letras, sin telemetría propia.
- 2 hilos de red + 1 de audio. Compilado con optimización para Haswell (i7 4ª gen).

## Compilar (desde macOS para Windows)
```
brew install mingw-w64
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
```
El `.exe` queda en `target/x86_64-pc-windows-gnu/release/ripfy.exe`.
