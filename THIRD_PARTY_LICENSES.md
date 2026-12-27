# Лицензии зависимостей ZVONOK

Основное приложение работает без дополнительных DLL. Для опционального сетевого интерфейса установщик поставляет Wintun.
Версии зависимостей зафиксированы в Cargo.lock. Условия лицензий приведены в исходниках соответствующих крейтов.

| Компонент | Лицензия |
| --- | --- |
| tokio, tracing, tracing-subscriber | MIT |
| serde, serde_json, uuid, thiserror, anyhow | MIT / Apache-2.0 |
| rusqlite | MIT |
| libsqlite3-sys / SQLite | MIT (обёртка); SQLite — public domain |
| opus / audiopus_sys | MIT (обёртки); libopus (Xiph.Org) — BSD-3-Clause |
| snow (Noise) | MIT / Apache-2.0 |
| ed25519-dalek, curve25519-dalek | BSD-3-Clause |
| chacha20poly1305, sha2, argon2, rand | MIT / Apache-2.0 |
| ringbuf | MIT |
| iroh / iroh-relay (n0) | MIT / Apache-2.0. [Исходники и лицензии](https://github.com/n0-computer/iroh) |
| bytes | MIT |
| crossbeam-channel, parking_lot | MIT / Apache-2.0 |
| eframe, egui, epaint, emath, ecolor | MIT / Apache-2.0 |
| winit, glutin, glow | Apache-2.0 (winit/glutin), MIT/Apache (glow) |
| pulldown-cmark | MIT |
| rfd | MIT |
| image, gif, image-webp, weezl, quick-error | MIT / Apache-2.0 |
| color_quant | MIT |
| windows / windows-sys (Microsoft) | MIT / Apache-2.0 |
| chrono, toml, base64, hex, if-addrs, socket2 | MIT / Apache-2.0 |

Шрифт Segoe UI НЕ распространяется с приложением: он читается из установленной
Windows (`C:\Windows\Fonts`) во время выполнения; при отсутствии используется
встроенный шрифт egui (Ubuntu/DejaVu-подобные, SIL OFL / MIT).

Classic Console Neue (assets/fonts/clacon2.ttf) встроен в EXE.
Автор указывает лицензию MIT для Classic Console Neue (Classic Console v2).
https://webdraft.hu/fonts/classic-console/
В файле версии 2.150 указано © DeeJayy 2011–2021.

MIT License

Copyright © 2011–2026, deejayy.hu

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

libopus и SQLite включены в EXE в виде статических библиотек, собранных из
исходников при сборке (cmake для libopus, cc для SQLite).

Опциональная Wintun 0.14.1 amd64 распространяется в установщике в исходном бинарном виде с лицензией WINTUN-LICENSE.txt. Используется публичный API. Источник https://www.wintun.net/ . Portable не включает DLL.

Исходный код TailRemote не включён в сборку. Сравнение и условия распространения описаны в docs/ИССЛЕДОВАНИЕ.md.
