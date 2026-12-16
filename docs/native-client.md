# Cliente nativo (protocolo do app de referência)

O Rusfty **não** usa a Web API pública do Spotify. O objetivo é reimplementar,
em Rust, o cliente desktop de referência: um processo nativo que hospeda a
interface XPUI em CEF e fala com os serviços internos pelo protocolo nativo.
Aqui, a camada de interface (egui) substitui o CEF/XPUI e a camada
`src/native/` substitui o core nativo.

## O que a evidência estática estabelece

Observado (`strings` do ELF de referência, hashes em `docs/reference.md`):

| Peça | Evidência | Papel inferido |
| --- | --- | --- |
| Resolução de access point | `https://apresolve.spotify.com/v2` | Mapear a sessão para um AP concreto antes de login/dealer |
| Tokens de cliente | `https://clienttoken.spotify.com/v1/clienttoken`, tipos `HashCash`, `ClientSecretHMAC`, `EvaluateJS` | Desafio → token curto usado nas chamadas seguintes |
| Login nativo | `https://login5.spotify.com/v4/login` (e v3), `accounts.spotify.com/login/ott/v2`, `oauth2/device/authorize` | Credenciais/OTT/tokens salvos → sessão |
| Dealer / Connect | `wss://dealer.g2.spotify.com` | Canal persistente de estado do player, dispositivos, fila e comandos (Mercury) |
| Metadados | `https://spclient.wg.spotify.com/playlist/v2/playlist/…`, `identity/v3/user/username/…`, `remote-config-resolver/v3/configuration`, `nebula/v1/configuration/attributes` | Playlists, identidade, configuração remota |
| Áudio | `spclient.wg.spotify.com/sneaktables/v2/hls/4/{source_id}/master.m3u8` e `{file_id}/audio.m3u8` | Entrega HLS do áudio (substitui o streaming OGG clássico) |
| Imagens | `https://i.scdn.co/image/…` | Capas por URL |

Bootstrap de sessão mais curto já implementado a partir do
[spotifast](https://github.com/crmne/spotifast) (MIT, ver
`THIRD_PARTY_LICENSES.md`; issues #1–#5): `src/native/auth.rs` traz o
grant PKCE de playback (identidade desktop + scope `streaming`, loopback
síncrono) que o ecossistema librespot troca por credencial reutilizável,
`src/native/credentials.rs` guarda esses grants atrás de uma trait de
credential store: memória (testes), `OsKeyringStore` no keyring do SO
via crate `keyring` v3 — serviço `rusfty`, conta = nome do slot, valor =
o mesmo JSON de `StoredToken` que o arquivo grava — como store primário
(issue #3), e `FileStore` 0600 como fallback de desenvolvimento e para o
caminho de runtime em que a criação do store no keyring falha;
`src/native/models.rs` traz os DTOs vendored do spotifast;
`src/native/http.rs` (issue #9, parte 1/3 da #4 na ordem
models → http → client → gateway) traz a camada HTTP síncrona
adaptada do `http.rs` do spotifast: agente ureq dedicado (timeout
global de 30 s por padrão), `ProxyConfig` mínimo próprio
(`None`/`System`/`Http`/`Socks5`/`Invalid` — inválido bloqueia, nunca
cai para conexão direta), classificação pura de status
(`classify`: sucesso/redirecionamento/retryable/terminal) e parse
JSON puro sobre `(status, corpo)` para o gateway da parte 3 reusar;
erros tipados nunca incluem corpo, URL ou credencial de proxy.
SOCKS5 funciona porque a feature `socks-proxy` do ureq 3.6.0 é vazia
(sem crate nova nem provider TLS; a implementação mora no ureq).
A parte 2/3 (issue #10) entrega `src/native/client.rs`, adaptado de
`api/client.rs` do spotifast: cliente Web API **pessoal** síncrono e
somente-leitura sobre `http`+`models` — `current_user` (`/me`),
`search_tracks` (`/search?type=track`), `playlist_tracks`
(`/playlists/{id}/items`, shapes clássico `track` e novo `item`) e
`liked_tracks` (`/me/tracks` seguindo `Page.next` até um teto de
páginas configurável). O grant é o `Slot::Personal` do credential
store, carregado por pedido: sem grant, falha `Unauthenticated`
explícita antes de qualquer chamada; perto de expirar (mesma margem
de `auth`), renova via `auth::refresh` e persiste a rotação sob a
geração do lease. Transporte e refresher são injetáveis — produção
usa `http::Http` e o refresher real; testes usam fakes roteados por
URL, sem rede. Ficam fora playback/mutações, retries/cooldown de
rate-limit e a divisão shared/personal (gateway da parte 3, issue
#11 — que entrega só a política pura `should_retry`, sem loop).
Decisão registrada: a Web API pessoal é a via de metadados do
spotifast; o spclient puro segue como alternativa documentada abaixo.
Esta camada ainda não está ligada à UI nem ao player.
A parte 3/3 (issue #11) entrega `src/native/gateway.rs`, adaptado em
conceito do `api/gateway.rs` do spotifast: gateway **síncrono e fino
sobre o `client`** (nenhum HTTP próprio, nenhum refresh duplicado —
o cliente segue dono do grant pessoal e do refresh perto da
expiração). `SessionState::from_store` deriva o estado só do
credential store, sem rede: sem grant `Slot::Personal` →
`Absent` (e `session_serves` é falso para toda operação); com grant
→ `Ready { client_id }` — presença, não verificação: o id da conta
Spotify só é conhecido após um `current_user` bem-sucedido, por
isso o tipo carrega o `client_id` do grant e não afirma identidade
de conta. O enum `Operation` (as quatro leituras do cliente) tem
`classify` puro: hoje todas são `Cacheable` com TTL sugerido por
operação (300 s para `CurrentUser`, 60 s para busca, playlist e
curtidas); `Volatile` fica reservado a futuras mutações.
`ApiGateway` espelha as quatro assinaturas do cliente sobre um
cache com relógio injetável e TTL configurável por operação
(`CachePolicy`): sucesso dentro do TTL coalesce pedidos sequenciais
iguais (dedup também normaliza limite de busca para o clamp 1..=50
do cliente e id de playlist URI/bare), **erro nunca é cacheado**
(a próxima chamada retenta o cliente), e `clear()`/`clear_all()`
esvaziam o cache para o sign-out. A política pós-401/retry do
original vira `should_retry` puro sobre `ClientError` +
`http::classify` (401 só na 1ª tentativa; status retryable e
falhas de transporte até `MAX_ATTEMPTS` tentativas no total),
**sem loop de retry nem cooldown no gateway**: honrar
`Retry-After` exigiria sleep/cooldown e o cliente nem expõe o
header (seu erro `Status` carrega só o código), e um retry pós-401
útil exige um seam de refresh forçado que o cliente ainda não tem
— o limite exato está no cabeçalho do módulo. Não portado do
gateway original, por falta de equivalente honesto sobre o cliente
síncrono: o roteamento dual-session shared/personal (`ApiSource`/
`plan` — aqui só existe a fonte pessoal), o fluxo de verificação
(`install`/`begin_verification`/`verification_client`, o estado
`Authorizing` e a espera em `client_for` sobre canais watch do
tokio), `home_context_token`/reuso de cliente prerelease, a
observação de acesso a playlist (`PlaylistAccess` — exige uma
leitura de metadados de playlist que o cliente não expõe), o sinal
`NetActivity` e o single-flight concorrente (chamadas síncronas
sequenciais não têm pedidos em voo para coalescer; fica para a
thread consumidora). Com models → http →
client → gateway, a extração da issue #4 está concluída e os
critérios do épico #1 (atribuição MIT em `THIRD_PARTY_LICENSES.md`,
cada arquivo com testes sintéticos, gates verdes) estão atendidos
**no escopo de código**: nenhuma verificação ao vivo é afirmada —
a troca real de grant, o keyring do SO e o playback Premium seguem
não verificados, como já registrado abaixo. O gateway ainda não
está ligado à UI nem ao player.
Isso **não** substitui a observação do fluxo login5 puro abaixo — são
duas vias de bootstrap distintas, registradas como decisão na issue #2.
A UI conclui esse bootstrap desde a issue #2 (`src/native/login.rs`):
o botão "Entrar (playback Spotify)" da barra lateral reserva o listener
loopback, abre a URL de autorização no navegador e deixa a espera, a
troca do código e a persistência do grant numa thread dedicada
(`rusfty-login`), com cancelamento; ao concluir, o engine conecta com
o mesmo lease de geração usado na escrita. A troca real com uma conta
própria **não foi verificada ao vivo** — os testes dirigem o fluxo
completo sobre porta efêmera, troca falsa e tokens sintéticos.

Inferido, **não** observado em execução: a ordem clienttoken → login5 →
apresolve → dealer (`AuthStage`), os schemas
protobuf, o framing do dealer, os algoritmos dos desafios do clienttoken e
o formato das chaves/licenças do HLS. Nada disso está implementado como
protocolo real: o
`StubNativeClient` falha explicitamente com `NotImplemented`/
`Unauthenticated` em vez de chutar payloads. As exceções entregues são
miolos puros, sem rede: o do desafio (issue #15) e o do apresolve
(issue #16, abaixo). O miolo do desafio: `src/native/clienttoken.rs` traz um
solver HashCash padrão (procura um nonce decimal tal que
`SHA-1("{header}:{nonce}")` tenha a quantidade pedida de bits zero à
esquerda, contados a partir do bit mais significativo, com limite de
tentativas → erro tipado, nunca loop infinito) e a máquina de estágio
mínima `ClientTokenChallenge` → `ClientTokenGranted` com TTL e relógio
injetáveis, validando o nonce por re-hash. O parser embutido usa um
**formato sintético de fixture** — texto `hashcash:<bits>:<header>`,
convenção local de teste documentada no cabeçalho do módulo, **não** o
formato real do serviço (que não foi observado). Os tipos `HMAC`/
`EvaluateJS`/`Unknown` retornam o erro explícito `UnsupportedChallenge`.
Nenhuma chamada de rede é feita e o stub continua falhando
explicitamente: `authenticate` não anda com isso.

## Engine de playback nativo (issue #5)

`src/native/player.rs` extrai o miolo de `spotifast/src/player.rs`
(MIT): sessão librespot, comandos (play/pause/next/previous/seek/
volume/shuffle/repeat/transfer/load), dobra de `PlayerEvent`s em
snapshot (`EngineState`, com `position_now` interpolado) e o watcher
de cluster do Connect para mudanças de outros dispositivos. Uma
thread dedicada (`rusfty-player`) dona um runtime tokio e o engine;
a UI só envia comandos por canal unbounded e faz polling de
eventos/snapshot — nunca bloqueia na rede nem no dispositivo de
áudio. Arquivos locais continuam no pipeline rodio atual como
fallback offline: `LoadSpec::from_queue` mapeia só as linhas remotas
(URI `track`/`episode`) da `domain::Queue`, e selecionar uma linha
local permanece no caminho rodio. O sink de áudio é próprio e fino,
sobre o rodio 0.22 já usado localmente (falha de dispositivo vira
`Err` na thread do player, nunca panic) — sem o `sink` fastframe, o
tap `vis`/EQ/limiter do spotifast, e sem backend embutido do
librespot (que puxaria um segundo rodio 0.21/cpal).

**decisão crates.io vs fork (avaliada na issue #5).** Base:
`librespot-* 0.8.0` publicado no crates.io, sem patch git. O fork
`crmne/librespot@4605310` adiciona sobre a 0.8.0: controles de fila
no Spirc (`clear_queue`/`add_to_queue`/`remove_next_track`), evento
distinto de audio-key recusada, `normalisation_report` (para os
visualizadores), snapshot de playback desconectado
(`disconnected_playback`/`restore_playback`), setup de socket dentro
do timeout do AP e leituras em faixa da playlist — correções de
Soloist/EQ/visualizador úteis ao spotifast, mas fora do miolo mínimo
aqui. O custo do fork (dependência git fixada por rev em todo build,
superfície de proveniência extra) não se paga sem um consumidor
dessas APIs; quando edição de fila ou retomada por snapshot forem
requeridas, o caminho é replicar o arranjo do spotifast
(`version = "0.8"` + `[patch.crates-io]` para o rev) e reavaliar.
Único resíduo da divergência: o build script da 0.8.0 publicada não
compila com `vergen-gitcl 1.0.8` + `vergen 9.1.0`; o `Cargo.toml`
fixa `vergen = "=9.0.6"` em build-deps, o mesmo pin que o fork
carrega (pin só de resolução — o Rusfty não tem build script).

Provider TLS: ring, instalado como default do processo
(`auth::ensure_crypto_provider`). A feature `rustls` do ureq fixa o
provider aws-lc, cujos objetos C não linkam sob MSVC `+crt-static`
(erros `LNK2019 __imp_*` no empacote Windows — falha pré-existente à
engine, desde a adoção do ureq). Por isso o ureq roda com
`rustls-no-provider` + `rustls-webpki-roots` e quem instala o
provider é o Rusfty, cobrindo também a stack do librespot.

Credencial: o grant de playback (`credentials::Slot::Playback`,
issue #3) vira credencial librespot só-token
(`Credentials::with_access_token`); o access point devolve o nome da
conta, dispensando o vínculo com conta da Web API que o spotifast
precisa para grants reutilizáveis. Antes de conectar, o worker
renova o grant se perto de expirar (`auth::refresh`, issue #2) e
persiste a rotação pelo `CredentialStore` sob a geração do lease.
O sign-in que produz esse grant pela UI está em `native/login.rs`
(issue #2), com saída pela barra lateral ("Sair da sessão nativa"
apaga o grant e para o engine).
`SessionEnded` dispara uma tentativa de reconexão com retomada da
faixa interrompida (sem loop de backoff). O engine arranca no boot
apenas quando há grant salvo no store — o keyring do SO, com fallback
para o arquivo 0600 somente quando a criação do store no keyring falha
em runtime (`playback_store`); sem grant, o app permanece local, como
antes. A leitura/escrita real no keyring do SO **não foi verificada ao
vivo**: os testes do `OsKeyringStore` rodam sobre o credential mock da
própria crate `keyring` com tokens sintéticos.
Playback real exige conta Premium própria: **não verificado ao
vivo** — os testes usam fixtures sintéticas (dobra de eventos,
mapeamento de fila, bridge pré-conexão), conforme a issue.

## Arquitetura-alvo

```
egui (telas: Início, Buscar, Sua biblioteca, Arquivos locais, miniplayer)
  └─ domínio (src/domain.rs): Uri, Track, Queue, PlaybackState
       └─ NativeClient (src/native/): authenticate, search, playlist,
          liked_songs_page, queue, playback_state, play/pause/next/…
            ├─ clienttoken  (desafios → token)
            ├─ login5/OTT   (credencial → sessão; nunca logar segredos)
            ├─ apresolve    (sessão → AP)
            ├─ dealer WS    (estado/fila/dispositivos em tempo real)
            ├─ spclient     (metadados: playlist, coleções, busca)
            └─ sneaktables  (HLS → segmentos → decoder → rodio)
```

Fontes de faixa têm duas origens atrás da mesma fila: arquivos locais
(já funcionando via `src/playback.rs`) e faixas remotas, que a engine
librespot da seção acima reproduz quando há sessão (convivendo com o
fallback local por seleção). O player local continua sendo o fallback
offline e o banco de testes do pipeline de áudio.

## Ordem de implementação (cada etapa exige observação da própria sessão)

1. **Observação em execução** — rodar o cliente de referência com uma
   conta própria em perfil descartável e registrar, sem credenciais:
   sequência de hosts, tamanhos/tempos e respostas não sensíveis. Não
   reutilizar tokens de terceiros nem contornar controles de acesso.
2. **Clienttoken** — reproduzir um desafio simples (hashcash) e guardar o
   token em memória com TTL. Entregue (issue #15, só o miolo puro):
   `src/native/clienttoken.rs` — solver HashCash padrão sobre fixtures
   sintéticas (formato local `hashcash:<bits>:<header>`, ver o parágrafo
   do clienttoken acima), `verify` por re-hash, tipos não-HashCash como
   `UnsupportedChallenge` explícito e a transição
   `ClientTokenChallenge` → `ClientTokenGranted` com `ClientToken`
   (`granted_at`/`ttl_secs`, `is_expired(now)` com relógio injetado;
   expirado volta a `ClientTokenChallenge` via `expired_back`). Pendente:
   o **POST real** ao `CLIENT_TOKEN` e o **formato real** do desafio,
   ambos aguardando observação da própria sessão — sem isso, o token
   aqui concedido é apenas sintético de fixture e não é enviado a
   serviço nenhum.
3. **Login5/OTT** — sessão a partir de credencial-digitada-pelo-usuário ou
   token salvo no keystore do SO; persistir só o mínimo retomável.
4. **Apresolve + dealer** — conectar no AP, assinar o tópico de estado do
   próprio dispositivo e espelhar play/pause/posição disparados fora.
   Preparação entregue (issue #16, só o parser/seletor puros):
   `src/native/apresolve.rs` — `parse_candidates` tolerante sobre
   `serde_json::Value`, tentando **nesta ordem, como hipóteses defensivas
   de fixture** (o formato real não foi observado, só a URL via strings
   do ELF): (a) objeto com chave única (`ap_url`/`accesspoint`/
   `accessPoint`/`ap`); (b) objeto com lista (`ap_url_list`/
   `accessPointList`/`aps`/`accesspoints`, itens string ou objetos com
   `url`/`ap_url`/`accesspoint`); (c) array no topo. Ordem dos candidatos
   preservada; JSON inválido → `Decode`, JSON válido sem forma →
   `NoCandidates`. `select_ap` escolhe o primeiro `https://` com host
   (só `std`, sem normalizar path/query além de trim); `dealer_url`
   deriva só a raiz `wss://<host>` (porta preservada como veio, sem
   inventar path — o path/framing do dealer não é conhecido);
   `advance_to_resolved` leva `Authenticated` → `AccessPointResolved`.
   Pendente: o **fetch real** ao `AP_RESOLVE`, o **formato real** da
   resposta e o **framing do dealer**, todos aguardando observação da
   própria sessão — nenhuma chamada de rede é feita nesta etapa.
5. **Spclient metadados** — playlist v2 e coleções (curtidas) antes da busca.
6. **Áudio HLS** — resolver master/media playlist, decodificar segmentos
   pelo mesmo pipeline do player local (rodio/symphonia).
7. **Paridade de telas** — portar rota a rota a partir dos módulos XPUI
   inventariados em `docs/reference.md` (home, search, your-library,
   collection-songs, collection-local-files, playlist, pip-mini-player),
   observando estados vazios/erro/foco/animações antes de desenhar.

## Limites honestos

- Reproduzir layout/fluxos observáveis é o alvo; fontes, ícones e assets
  do pacote de referência **não** são copiados para o Rusfty.
- O protocolo interno pode mudar a cada release do cliente: cada nova
  versão exige re-registrar hash/evidência e revalidar as constantes em
  `src/native/endpoints.rs` (teste `observed_endpoints_are_https_or_wss`
  só trava o formato, não a validade do contrato).
- Sem conta Premium própria e sem observação da própria sessão, as
  etapas 2–6 permanecem não verificadas — o código diz isso na UI
  ("Sessão nativa: não autenticada") em vez de fingir um catálogo.
- Grants salvos só no `FileStore` 0600 antes do keyring do SO não são
  migrados automaticamente quando o keyring abre: sem migração
  silenciosa, o `load` não enxerga o arquivo e o usuário refaz o
  sign-in uma vez; o arquivo antigo fica intocado (o sign-out no
  keyring não o apaga) e pode ressurgir se o keyring voltar a falhar na
  criação e o fallback de arquivo for usado.
- A geração anti-stale do credential store é em-processo (`AtomicU64`
  por instância): rejeita escritas de leases anteriores ao sign-out
  dentro do processo, mas não coordena instâncias nem processos, e
  zera a cada restart — mesma semântica de `MemoryStore`/`FileStore`.
- As operações no keyring do SO são síncronas atrás da trait e podem
  bloquear até o sistema responder (inclusive um prompt de desbloqueio
  do secret-service); erros de plataforma viram `StoreError::Io` no
  save e `None` no load, nunca panic.
