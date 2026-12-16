# Arquitetura e roteiro

O Rusfty é uma reimplementação em Rust do cliente desktop de referência:
egui/eframe substitui o CEF que hospeda a XPUI, Rodio decodifica e reproduz
o áudio, e o módulo `native` substitui o core nativo do cliente (login5,
clienttoken, apresolve, dealer/Connect, spclient, áudio HLS). **Não** usa
a Web API pública. Detalhes do protocolo inferido e dos limites estão em
[native-client.md](native-client.md). A reprodução remota roda sobre
librespot (issue #5) atrás de uma bridge com thread dedicada; o
catálogo spclient/login5 puro segue pendente de observação.

Camadas atuais:

- `src/main.rs` — janela, barra lateral de rotas (Início, Buscar, Sua
  biblioteca, Arquivos locais), lista/fila e barra inferior do player.
  A busca filtra a fila local por título/artista/álbum; a fila mantém a
  ordem de inclusão e o avanço automático.
- `src/playback.rs` — abre a saída de áudio uma vez, decodifica arquivos
  locais, comunica o término uma vez e só troca a seleção após abertura
  bem-sucedida.
- `src/domain.rs` — tipos do domínio espelhando os módulos XPUI:
  `Uri` (spotify:track/album/…), `Track`, `Queue`, `PlaybackState`.
- `src/session.rs` — persistência da sessão local (issue #13):
  `SessionState` (`version`, caminhos locais, `current`, `volume`,
  toggles de extensão) em `session.json` no mesmo `config_dir` do
  player nativo; escrita atômica via temporário + rename, restauração
  tolerante (ausente → vazio; corrompido/versão desconhecida → erro
  visível; caminhos sumidos são descartados). Nenhum campo de
  credencial existe no struct nem no JSON.
- `src/native/` — contrato `NativeClient`, estágios de bootstrap
  (`AuthStage`) e constantes de endpoint observadas no ELF. Implementação
  remota ainda é stub explícito (`NotImplemented`/`Unauthenticated`).
  Submódulos vindos do spotifast (MIT, `THIRD_PARTY_LICENSES.md`):
  `auth` (PKCE de playback síncrono), `credentials` (trait de credential
  store; memória para testes, `OsKeyringStore` no keyring do SO via crate
  `keyring` como primário e arquivo 0600 como fallback de
  desenvolvimento/runtime, issue #3), `models` (DTOs vendored) e
  `http` (agente ureq síncrono dedicado com `ProxyConfig` mínimo,
  classificação pura de status e parse JSON puro, ainda sem consumo
  pela UI/player — parte 1/3 da issue #4, issue #9) e `client`
  (cliente Web API pessoal síncrono somente-leitura sobre
  `http`+`models`: `/me`, busca de faixas, itens de playlist e
  curtidas paginadas, com grant `Slot::Personal`, refresh injetável
  e transporte injetável para testes; ainda sem consumo pela UI —
  parte 2/3 da issue #4, issue #10) e `gateway` (gateway síncrono
  fino sobre `client`, issue #11, parte 3/3 da issue #4):
  `SessionState` derivado só da presença do grant `Slot::Personal`
  no credential store (`Ready` carrega o `client_id` do grant,
  nunca um id de conta verificado — sem chamada de rede), enum
  `Operation` das quatro leituras com `classify` puro (todas
  cacheáveis, TTL sugerido por operação), cache curto com TTL
  configurável por operação e relógio injetável (sucesso cacheado
  dentro do TTL coalesce pedidos sequenciais iguais; erro nunca é
  cacheado; `clear`/`clear_all` para o sign-out) e política pura
  `should_retry` (401 uma vez; status retryable/transporte até
  `MAX_ATTEMPTS`) **sem** loop de retry/cooldown real. Com isso a
  ordem de extração da issue #4 está concluída
  (models → http → client → gateway) e os critérios do épico #1
  (atribuição MIT, arquivos extraídos com testes sintéticos e
  gates verdes) estão atendidos no escopo de código — nenhuma
  verificação ao vivo é afirmada (troca de grant, keyring do SO e
  playback Premium seguem não verificados). A UI ainda não consome
  `client`/`gateway`.
  Issues #1–#5.
  `login` (issue #2, original do Rusfty) orquestra o sign-in na UI:
  thread dedicada dona do listener loopback/troca/persistência, com
  cancelamento e outcome por canal — a troca real com conta própria
  segue não verificada ao vivo.
  `player` (issue #5) é o engine librespot extraído do `player.rs` do
  spotifast — sessão/comandos/eventos/cluster, sem sink/vis/fastframe
  — sobre a 0.8.0 do crates.io, com sink rodio próprio e bridge de
  thread/canais; decisão crates.io-vs-fork em `native-client.md`.
- `src/shortcuts.rs` — mapa puro de teclado do player (issue #14):
  duas camadas sobre `(Key, modificadores, foco) -> ação`
  (`Layer::AlwaysOn` de transporte sempre ativo — Espaço sem foco em
  widget e Ctrl+setas mesmo com texto focado — e `Layer::Extension`,
  o porte do `keyboardShortcut`, sob o toggle da sidebar), mapa de
  media keys (`MediaKey`/`media_key_action`) e
  `media_key_from_egui_key`, hoje `None` para tudo (ver limite abaixo).
- `src/spicetify/` — compatibilidade declarativa com Spicetify
  (`config.ini` + temas `color.ini` → paleta egui); JS não é honrável
  num hospedeiro sem DOM (ver [spicetify.md](spicetify.md), issue #6).

## Próximas etapas

1. Observar em execução, com conta própria em perfil descartável, a
   sequência clienttoken → login5 → apresolve → dealer; registrar hosts e
   formatos sem segredos em `docs/reference.md`.
2. Implementar estágios nessa ordem, um por vez, cada um com teste sobre
   fixture sintética (nunca token/credencial real em teste).
3. Completar o player local: edição/reordenação da fila entregue
   (issue #12) e persistência da sessão local entregue neste escopo
   (issue #13 — só fila de arquivos locais, seleção parada, volume e
   toggles de extensão em `session.json` no diretório de configuração;
   nenhuma credencial/token entra nesse arquivo e a sessão remota
   nunca é salva aqui); teclas multimídia (issue #14) entregue neste
   escopo honesto: atalhos de transporte sempre ativos
   (`src/shortcuts.rs`, camada AlwaysOn independente do toggle) e mapa
   puro de media keys pronto. As teclas de mídia do SO, porém, ainda
   não chegam ao app: o egui 0.33.3 não tem variantes `Media*` no enum
   `Key` (termina em `BrowserBack`), então dependem de exposição pelo
   egui/eframe — limite registrado em `media_key_from_egui_key`, não
   como feito.
4. Portar as telas restantes do inventário XPUI (home, playlist,
   miniplayer) observando estados vazios, falhas, atalhos, foco e
   animações antes de desenhar; registrar cada observação na matriz.
5. Em cada atualização da referência, registrar o novo hash, comparar a
   estrutura dos artefatos e revisar apenas os contratos afetados
   (endpoints, estágios de auth, rotas).

## Gates

O workflow executa formatação, Clippy com avisos tratados como erros,
testes e build de distribuição em Linux, Windows e macOS. Execute os
mesmos comandos localmente antes de enviar mudanças. Valide cada pacote
em uma sessão limpa, abrindo um arquivo, pausando, retomando e conferindo
o atalho no perfil de teste. Em Linux, valide X11 e Wayland para mudanças
de janela ou renderização.

O [procedimento de desempenho](performance.md) mede janela X11, memória
PSS, CPU em repouso e tamanho do artefato no Linux. Para comparar versões
ou clientes, registre arquitetura, compositor, resolução e cenário.
Estenda a medição para reprodução, Wayland, GPU e a memória equivalente
em outras plataformas antes de avaliar a meta completa.
