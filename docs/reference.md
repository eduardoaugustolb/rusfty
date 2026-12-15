# Cliente de referência

## Passo a passo da inspeção

1. Localizar a instalação real. Nesta máquina, o Spotify Launcher
   armazenava a distribuição em
   `~/.local/share/spotify-launcher/install/usr/share/spotify/`
   (alternativa antiga: `~/.local/share/spotify-launcher/install/usr/share/spotify/`).
2. Usar REA `inspect_elf_dependencies` no binário `spotify` e confirmar a
   biblioteca com `readelf -d`. O ELF x86-64 tem 64.450.056 bytes, declara
   23 dependências e liga a `libcef.so` — ou seja, o cliente de referência
   **não é Electron**: é um hospedeiro nativo CEF servindo a interface
   XPUI. SHA-256 `94a6e31d9b041da03c4dca60aa3ee02e0f2df051e50509920f1c1c2f036baa7e`.
   Evidência REA `ev_67eb8974ae36b951a77bc621a71e1eb6f9db1465aa006c819716db4fe9ffea81`.
   `libcef.so` SHA-256 `30396b5f93d84df3f0ad8ecf083f75fd72c09fbda4a8fc799febc973536e210f`.
3. Inventariar `Apps/xpui.spa` com `unzip -Z1`: 643 entradas (202 JS, 95 CSS,
   fontes Circular/SpotifyMix, i18n). SHA-256
   `43f9019e7a6f7788f53764581bfcbe1abfcbadc0a555698a50bd73c03ca9c5af`.
   `Apps/login.spa`: 139 entradas, SHA-256
   `71490f246c49b1c7d3a7ae57395adf3198d5952e870e365b2d453d7da38262e0`.
4. Extrair módulos selecionados (`index.html`, `home-v2.js`,
   `xpui-routes-search.js`, `xpui-routes-your-library-x.js`,
   `xpui-routes-collection-songs.js`, `xpui-routes-collection-local-files.js`,
   `xpui-routes-playlist.js`, `xpui-pip-mini-player.js`) para pasta
   temporária e executar REA `analyze_javascript_application` com
   `format: directory`, `detail: summary`, `semantic_analysis: structure-only`.
   Evidência REA `ev_e822a6f11a4c37c68b82999b5a558539904627a814b49c1130a7c110c53d9fbd`
   (resumo `ev_f6241222923122675d9ffa84d56fbee3a3a6a4640eb892912cf70bff973fc764`).
   Para `login.js`/`index.html` do `login.spa`, mesma análise:
   evidência `ev_cd8e61129c4751023c500af218032bfda6bb6846c168ecb5b01d4957393f31fd`
   (resumo `ev_b16010b4be1c51dfa539c81b9e7fcd117217fc3243cff9534753ebdfea13e981`;
   `login.js` excedeu o orçamento de alias states — cobertura parcial declarada).
5. Extrair endpoints do core nativo com `strings -a spotify | grep -Eo
   'https?://…'`: `apresolve.spotify.com/v2`, `login5.spotify.com/v{3,4}/login`,
   `clienttoken.spotify.com/v1/clienttoken` (com tipos de desafio HashCash,
   HMAC secret e EvaluateJS nas strings), `wss://dealer.g2.spotify.com`,
   `spclient.wg.spotify.com/playlist/v2/playlist/`, `identity/v3/user/username/`,
   `remote-config-resolver/v3/configuration`, `nebula/v1/configuration/attributes`,
   `sneaktables/v2/hls/4/{source_id}/master.m3u8` e `{file_id}/audio.m3u8`,
   `i.scdn.co/image/`. Constantes espelhadas em `src/native/endpoints.rs`.
6. Registrar a conclusão como estática. Nomes de módulos/rotas e strings
   provam existência de peças, não ordem de execução, payloads, framing
   do dealer nem algoritmos de desafio. Tudo isso exige observação em
   execução da própria sessão (ver `docs/native-client.md`).

| Fluxo / rota XPUI | Cliente de referência | Rusfty |
| --- | --- | --- |
| Login (`login.spa`) | `login5`/OTT/clienttoken no core nativo | Stub explícito; estágios modelados em `AuthStage` |
| Início (`home-v2.js`) | Módulo identificado; comportamento pendente | Rota Início com fila local; seções remotas pendentes |
| Buscar (`xpui-routes-search.js`) | Módulo identificado | Busca local por título/artista/álbum; catálogo via spclient pendente |
| Sua biblioteca (`xpui-routes-your-library-x.js`) | Módulo identificado | Rota com Arquivos locais funcional; coleções remotas desabilitadas |
| Coleção de músicas (`xpui-routes-collection-songs.js`) | Módulo identificado | Pendente (requer sessão nativa) |
| Arquivos locais (`xpui-routes-collection-local-files.js`) | Módulo identificado | Lista local funcional (incluir, buscar, tocar) |
| Playlist (`xpui-routes-playlist.js`) | Módulo identificado | Pendente (playlist v2 via spclient) |
| Reprodução | Dealer/Connect + áudio HLS `sneaktables` | Player local (rodio) funcional; remoto via engine librespot (`src/native/player.rs`, issue #5) com bridge de thread — não verificado ao vivo sem conta Premium própria |
| Fila | Estado via dealer | Avanço local na ordem de inclusão |
| Miniplayer (`xpui-pip-mini-player.js`) | Referências a `documentPictureInPicture` e comandos de transporte | Pendente |
| Sincronização/animações | Observação em execução pendente | Pendente |

Ao repetir a inspeção, compute os hashes com `sha256sum`. Registre
seletores, escopo, conclusões e lacunas. Para evidência de interface,
descreva o estado inicial, os passos e o resultado sem registrar dados de
uma conta pessoal nem segredos.
