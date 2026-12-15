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
credential store (memória/arquivo 0600 de desenvolvimento; keystore do SO
é a etapa seguinte), e `src/native/models.rs` traz os DTOs vendored do spotifast.
Isso **não** substitui a observação do fluxo login5 puro abaixo — são
duas vias de bootstrap distintas, registradas como decisão na issue #2.

Inferido, **não** observado em execução: a ordem clienttoken → login5 →
apresolve → dealer (`AuthStage`), os schemas
protobuf, o framing do dealer, os algoritmos dos desafios do clienttoken e
o formato das chaves/licenças do HLS. Nada disso está implementado: o
`StubNativeClient` falha explicitamente com `NotImplemented`/
`Unauthenticated` em vez de chutar payloads.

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
(já funcionando via `src/playback.rs`) e faixas remotas do protocolo
nativo (pendentes). O player local continua sendo o fallback offline e o
banco de testes do pipeline de áudio.

## Ordem de implementação (cada etapa exige observação da própria sessão)

1. **Observação em execução** — rodar o cliente de referência com uma
   conta própria em perfil descartável e registrar, sem credenciais:
   sequência de hosts, tamanhos/tempos e respostas não sensíveis. Não
   reutilizar tokens de terceiros nem contornar controles de acesso.
2. **Clienttoken** — reproduzir um desafio simples (hashcash) e guardar o
   token em memória com TTL.
3. **Login5/OTT** — sessão a partir de credencial-digitada-pelo-usuário ou
   token salvo no keystore do SO; persistir só o mínimo retomável.
4. **Apresolve + dealer** — conectar no AP, assinar o tópico de estado do
   próprio dispositivo e espelhar play/pause/posição disparados fora.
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
