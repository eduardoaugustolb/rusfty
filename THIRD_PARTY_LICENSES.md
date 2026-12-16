# Licenças de terceiros

## spotifast — módulos extraídos (MIT)

Os seguintes arquivos foram extraídos/adaptados de [crmne/spotifast](https://github.com/crmne/spotifast) v0.18.0 (clonado em 2026-12-15), sob a licença MIT reproduzida abaixo:

- `src/native/auth.rs` — adaptado de `src/auth.rs` (edição síncrona, sem tokio)
- `src/native/credentials.rs` — adaptado de `src/credentials.rs` (trait síncrona, slots playback/personal)
- `src/native/http.rs` — adaptado de `src/http.rs` (edição síncrona sobre ureq; `ProxyConfig` mínimo próprio, issue #9)
- `src/native/client.rs` — adaptado de `src/api/client.rs` (edição síncrona somente-leitura sobre `native::http`+`models`; transporte e refresh injetáveis, issue #10)
- `src/native/gateway.rs` — adaptado em conceito de `src/api/gateway.rs` (gateway síncrono fino sobre `client`: `SessionState` do credential store, `Operation`/`classify`, cache curto com TTL por operação e relógio injetáveis, política pura `should_retry`; sem o roteamento dual-session/verificação/`NetActivity` do original, issue #11)
- `src/native/models.rs` — vendored de `src/api/models.rs` (DTOs; poda incremental, issue #4)
- `src/native/player.rs` — miolo extraído de `src/player.rs` (sessão/comandos/eventos/cluster; sem sink/vis/fastframe, issue #5)

## keyring 3.6.3 — credential store do SO (MIT OR Apache-2.0)

Dependência crates.io `keyring` 3.6.3 (hwchen/keyring-rs, licença
`MIT OR Apache-2.0` declarada no `Cargo.toml` do crate), usada como
biblioteca atrás de `OsKeyringStore` (issue #3) — Secret Service/
keyutils no Linux, Credential Manager no Windows, Keychain no macOS.
Nenhum código extraído; só a API pública do crate.

## librespot 0.8.0 — crates `librespot-*` (MIT)

Dependências crates.io `librespot-audio`, `librespot-connect`,
`librespot-core`, `librespot-metadata`, `librespot-oauth`,
`librespot-playback` e `librespot-protocol` 0.8.0, sob a licença MIT
dos projetos librespot (ver o `license = "MIT"` de cada crate). São
usadas como bibliotecas, sem patch git para forks.

Copyright (c) 2026 Carmine Paolino

MIT License

Copyright (c) 2026 Carmine Paolino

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
