# Лицензии зависимостей ZVONOK

Все зависимости статически линкуются в ZVONOK.exe; внешних DLL не требуется.
Точные тексты лицензий — в исходниках крейтов (Cargo registry) и в Cargo.lock.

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

Classic Console Neue (`assets/fonts/clacon2.ttf`, добавлен пользователем 19.12.2026)
встраивается в EXE. В архиве поставки лицензионный файл отсутствовал; автор шрифта —
VileR (int10h.org). Перед публичным распространением сборки условия лицензии
шрифта следует уточнить у правообладателя; для внутреннего использования
шрифт применён по явному указанию пользователя.

libopus и SQLite включены в EXE в виде статических библиотек, собранных из
исходников при сборке (cmake для libopus, cc для SQLite).
