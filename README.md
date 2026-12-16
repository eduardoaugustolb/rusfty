<img src="assets/icon.svg" width="64" height="64" alt="">

# Rusfty

Cliente de áudio desktop em Rust, com identidade visual própria. Reproduz arquivos locais com busca, avanço automático, controle de posição e volume.

## Executar

1. Instale o toolchain Rust estável. No Linux, instale os headers de ALSA, xkbcommon e D-Bus (build do keyring do SO, issue #3), por exemplo `libasound2-dev`, `libxkbcommon-dev` e `libdbus-1-dev` no Ubuntu.
2. Na raiz do repositório, execute `cargo run --locked`.
3. Arraste arquivos de áudio para a janela, informe o caminho no campo de inclusão ou passe caminhos após `cargo run --locked --`. Selecione uma faixa para ouvir.
4. A reprodução avança pela ordem de inclusão. O filtro afeta apenas a lista exibida. Use a barra inferior para pausar, ajustar o volume, mudar a posição em arquivos com duração conhecida ou selecionar uma faixa adjacente.

## Cliente nativo

O Rusfty reimplementa o cliente desktop de referência em Rust — sem Web API pública: a interface espelha as rotas do app oficial (Início, Buscar, Sua biblioteca, Arquivos locais) e a camada `src/native/` mira o protocolo nativo (clienttoken → login5 → apresolve → dealer, metadados spclient e áudio HLS). Hoje os arquivos locais tocam de ponta a ponta pelo pipeline rodio, e as faixas remotas têm engine librespot (`src/native/player.rs`) atrás de uma bridge com thread dedicada — que arranca quando há grant de playback salvo — obtido pelo botão "Entrar (playback Spotify)" da barra lateral, que abre o navegador e salva o grant no credential store — e exige conta Premium (ainda não verificado ao vivo); catálogo/busca remotos seguem como falha explícita. Estado, evidências e ordem de implementação em [docs/native-client.md](docs/native-client.md).

## Gerar e instalar

| Sistema | Gerar | Integrar à área de trabalho |
| --- | --- | --- |
| Linux | `./scripts/package.sh` gera `.tar.xz` em `dist/`. Defina `APPIMAGETOOL` com o caminho absoluto de uma ferramenta confiável para gerar também o AppImage. [AppImageTool](https://github.com/AppImage/appimagetool/releases/tag/1.9.1) | Extraia o tar e execute `./install-linux.sh`. Para o AppImage, mantenha o instalador e `rusfty.svg` juntos e forneça o caminho do AppImage como argumento. |
| Windows | `cargo rustc --release --locked -- -C target-feature=+crt-static` em Windows produz `target/release/rusfty.exe`. Também há um [build cruzado para Windows x86-64 a partir do Linux](docs/distribution.md). | Execute `scripts/install-windows.ps1 -Binary <caminho-do-exe>` em PowerShell. |
| macOS | `./scripts/package.sh` produz um binário Mach-O para a arquitetura do host. | Execute `./install-macos.sh` na pasta `dist/` para criar o bundle em `~/Applications` e um atalho no Desktop. |

Cada binário pode ser iniciado diretamente, dentro do ambiente gráfico e de áudio correspondente. Os instaladores integram arquivos locais por usuário. Use arquivos produzidos pelo seu build ou obtidos de uma origem em que confie. O macOS pode exigir assinatura e notarização para distribuição pública.

Os pacotes Linux usam glibc e ALSA da distribuição. Em hosts sem FUSE, execute o AppImage com a variável `APPIMAGE_EXTRACT_AND_RUN=1`.

## Desenvolvimento

- [Arquitetura, roteiro e gates](docs/architecture.md)
- [Benchmark de inicialização, memória e CPU no Linux](docs/performance.md)
- [Evidências da instalação de referência e matriz de fluxos](docs/reference.md)
- [Protocolo do cliente nativo e roteiro de implementação](docs/native-client.md)
- [Compatibilidade com Spicetify (config/temas; JS fora do hospedeiro)](docs/spicetify.md)
- [Licenças de terceiros (spotifast MIT)](THIRD_PARTY_LICENSES.md)
- [Contexto para agentes](AGENTS.md)
