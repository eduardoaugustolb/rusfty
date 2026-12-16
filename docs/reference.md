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
7. Cliente web (`https://www.spotify.com/` → 301 para
   `https://open.spotify.com/`), observado em 2026-12-16 sem login, em
   perfil limpo descartável. Arquivos brutos em `.evidence/web-spotify/`:
   `index.html` SHA-256
   `aa7b84eb02d2ad0f4ae009b7a7257bd482836491c250b18101f0b245d9c886d0`
   (variante do bundle principal `web-player.70b068fc.js`, SHA-256
   `55bf4ab7902d8dfab070be3b42ffbac2396a1641be24e459f3c70aa71808a54d`),
   `index-7706c9cd.html` SHA-256
   `4aad36b4b7e1b79e941d96da2f0fe7087d2c8f0bf4c0c61b3cd4500b313381ec`
   (bundle `web-player.7706c9cd.js`, SHA-256
   `e54cf4d126e7df0fdc6ca517e36d3969ea1f3ef19e57148c55ab3672a49fdb91`),
   `vendor~web-player.e3d09034.js` SHA-256
   `816787fd3c6ff870da8b2e6d9f8d9c4fa87446013f60b0c86362e34763b2fe30`,
   `encore~web-player.ab7c48f8.js` SHA-256
   `a362a4b3c0cabe055b159f3e130cf506574451b393d8e97ac75545c300545b5d` e o
   manifesto PWA `manifest-web-player.1609946b.json` (declarado
   `display: standalone`, `start_url` com `utm_source=pwa_install`). O
   índice variou entre requisições (dois bundles principais, mesmo
   conjunto de 45 strings `xpui-routes-*`; causa da variação desconhecida).
   REA estático `analyze_javascript_application` (`directory`, `summary`,
   `structure-only`): evidência `ev_8eb855645856703dd070d4c3b596d6b804669049ac0140606cff84597b060314`
   (resumo `ev_134bd5bf3c1184b3da3a303ee4ffa66c2c8ef7b795e9f95ba3ff031a90fe30aa`),
   com cobertura parcial declarada — `web-player` estourou o heap de
   1 GiB e `vendor` excedeu 524288 alias states (retry com heap de 4 GiB,
   evidência `ev_8b259b776febc1e2f93e986c81a001418446e2917abcccd55be4b2c0d5273740`,
   parou no mesmo limite de alias); a vista de rotas
   (`ev_3de3be75c98f5693c5b74fb24c204401de2688ec91b95fc376f32f9e6b1d4af5`)
   retornou vazia por essa parcialidade, não como ausência. Facetas
   Electron zeradas nos bundles web (sem BrowserWindow/preload/IPC).
   REA runtime `capture_browser_scenario` (Chromium 160 do Playwright,
   launch com perfil temporário pelo REA; Brave local estourou o prazo de
   launch): evidência `ev_6c34080a9a3e015555a3774f7242524711f63258a7e38edfc56b9a74278ede77`
   (resumo `ev_7ba421819a8813121507a3fddf9eb78f16706204bfe57cd1ab65ad5aab151292`;
   150 transações retidas, 94 eventos descartados por orçamento — cauda
   incompleta). Na carga anônima: `apresolve.spotify.com/?type=dealer-g2&type=spclient`
   ×3, `GET open.spotify.com/api/token?reason=init&productType=web-player&totpVer=61`,
   `POST clienttoken.spotify.com/v1/clienttoken` ×1,
   `POST gue1-spclient.spotify.com/remote-config-resolver/v3/unauth/configuration`,
   `GET spclient.wg.spotify.com/widevine-license/v1/application-certificate`,
   `GET spclient.wg.spotify.com/library-import/v1/eligible`,
   `POST api-partner.spotify.com/pathfinder/v2/query` ×2, manifesto PWA ×1
   e 54 scripts. Os chunks lazy do runtime têm os mesmos nomes-base dos
   arquivos do `xpui.spa` (`home-v2`, `xpui-routes-your-library-x`,
   `dwp-*`, `xpui-root-dialogs`…): é a mesma XPUI com hospedeiro
   diferente — webpack servido de `open.spotifycdn.com/cdn/build/web-player/`
   no navegador, contra o `.spa` servido pelo CEF no desktop. Das rotas
   `xpui-routes-*`, 43 são comuns; só no desktop
   `xpui-routes-desktop-settings` (e arquivos `xpui-desktop-*`,
   `desktop-update-notification`), só no web as strings
   `xpui-routes-download-page` e `xpui-routes-web-settings`. O desktop
   segue CEF, não Electron: re-verificado nesta sessão no mesmo ELF
   (SHA-256 do passo 2 inalterado), 23 `DT_NEEDED` com `libcef.so`
   (REA `ev_4c94674726f9e4e0a0d8a506d5c95f87cda51b2bd89e7a8b75dbd05b482f0af3`;
   vista needed `ev_dc387a651c158b340f13c9c801e0476b53de2da1f785043556d2b8483d4edf82`).
   Plataforma só-web observada/inferida das strings: EME
   Widevine/FairPlay/PlayReady (licenças em `spclient` e `@webgate`),
   MediaSource, `seektables.spotifycdn.com/v1/seektable/…`, service
   worker Workbox em `/service-worker.js`, Cast e reCAPTCHA — nada disso
   é contrato do cliente nativo. Limites: nenhum fluxo autenticado foi
   exercitado (login, reprodução de faixa, framing do dealer e refresh
   de token seguem não observados; a ausência de host `dealer` nas
   transações HTTP retidas não afirma ausência do websocket).
   Bundle REA da sessão salva em `.evidence/rea-web-player-bundle.json`
   (16 registros) para reimportar os IDs acima.

| Fluxo / rota XPUI | Cliente de referência | Rusfty |
| --- | --- | --- |
| Login (`login.spa`) | `login5`/OTT/clienttoken no core nativo | Stub explícito; estágios modelados em `AuthStage` |
| Início (`home-v2.js`) | Módulo identificado; comportamento pendente | Rota Início com fila local; seções remotas pendentes |
| Buscar (`xpui-routes-search.js`) | Módulo identificado | Busca local por título/artista/álbum; catálogo via spclient pendente |
| Sua biblioteca (`xpui-routes-your-library-x.js`) | Módulo identificado | Rota com Arquivos locais funcional; coleções remotas desabilitadas |
| Coleção de músicas (`xpui-routes-collection-songs.js`) | Módulo identificado | Pendente (requer sessão nativa) |
| Arquivos locais (`xpui-routes-collection-local-files.js`) | Módulo identificado | Lista local funcional (incluir, buscar, tocar) |
| Playlist (`xpui-routes-playlist.js`) | Módulo identificado | Pendente (playlist v2 via spclient) |
| Reprodução | Dealer/Connect + áudio HLS `sneaktables`; no web, EME Widevine/FairPlay/PlayReady + MediaSource e `seektables` | Player local (rodio) funcional; remoto via engine librespot (`src/native/player.rs`, issue #5) com bridge de thread — não verificado ao vivo sem conta Premium própria |
| Hospedeiro web (PWA) | Mesma XPUI em chunks `cdn/build/web-player/`; service worker, manifesto instalável; rotas web-only `download-page`/`web-settings` | Fora de escopo (hospedeiro egui nativo); variantes e plataforma web não são contrato do cliente nativo |
| Fila | Estado via dealer | Avanço local na ordem de inclusão |
| Miniplayer (`xpui-pip-mini-player.js`) | Referências a `documentPictureInPicture` e comandos de transporte | Pendente |
| Sincronização/animações | Observação em execução pendente | Pendente |

Ao repetir a inspeção, compute os hashes com `sha256sum`. Registre
seletores, escopo, conclusões e lacunas. Para evidência de interface,
descreva o estado inicial, os passos e o resultado sem registrar dados de
uma conta pessoal nem segredos.
