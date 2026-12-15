# Desempenho no Linux

## Repetir a medição

1. Instale Bun, Xvfb, xauth, xprop e as ferramentas padrão do Linux que fornecem `setsid`, `getconf` e `uname`.
2. Gere o executável com `cargo build --release --locked` ou gere os pacotes seguindo o [guia de instalação](../README.md).
3. Execute cada variante num display X11 isolado. Na mesma máquina, use a mesma resolução e o mesmo renderizador. A opção `-B` do `glxinfo` informa o renderizador do display.

```bash
mkdir -p .evidence
xvfb-run -a -s '-screen 0 1280x720x24' \
  bun scripts/bench-linux.ts Rusfty target/release/rusfty \
  > .evidence/bench-rusfty-elf.json

APPIMAGE_EXTRACT_AND_RUN=1 xvfb-run -a -s '-screen 0 1280x720x24' \
  bun scripts/bench-linux.ts Rusfty dist/rusfty-linux-x86_64.AppImage \
  > .evidence/bench-rusfty-appimage.json
```

O script usa um perfil temporário por comando, compartilhado entre cinco lançamentos. Caches de disco e do sistema podem aquecer entre execuções. A janela é reconhecida pelo título X11 e pelo PID do grupo da aplicação, consultados a cada 40 ms. Essa medida inclui a inicialização do processo e o intervalo até a próxima consulta. A prontidão para receber entrada exige um teste próprio.

Após observar a janela, o script aguarda um segundo e mede CPU por três segundos. A CPU é expressa como percentual de um núcleo lógico, e o PSS é uma amostra de memória proporcional à participação de cada processo nas páginas compartilhadas. O escopo é o grupo de processos criado pelo script. Serviços externos, processos que mudam de grupo e o próprio Xvfb ficam fora da amostra. O JSON inclui cada execução, as medianas, o tamanho e o SHA-256 do arquivo executado.

O binário de release tem os símbolos removidos para reduzir o tamanho de distribuição. Para investigar um travamento com símbolos, compile com `CARGO_PROFILE_RELEASE_STRIP=none cargo build --release --locked` e guarde o binário dessa compilação.

A linha de base cobre repouso em X11 com renderização por software. A reprodução, o uso de GPU em sessão gráfica real e a comparação com o cliente oficial em cenários equivalentes exigem medições próprias.

## Primeira linha de base

Linux x86-64, kernel `7.3.5-2-cachyos`, Ryzen 5 5625U, Xvfb com tela de 1280 × 720 e Mesa llvmpipe (LLVM 23.1.5). O AppImage da versão anterior à integração de catálogo foi executado em modo de extração. O Spotify de referência, aberto sob um perfil temporário em Xvfb, ficou sem janela identificada pelo teste de prontidão no intervalo de observação. A tentativa ficou fora da comparação.

| Artefato | Release padrão anterior | Release com remoção de símbolos |
| --- | ---: | ---: |
| ELF Linux | 18.617.608 bytes | 13.771.184 bytes |
| AppImage Linux | 6.564.344 bytes | 5.966.328 bytes |
| Tar.xz Linux | — | 3.916.292 bytes |

Medianas de cinco execuções por artefato no release com símbolos removidos:

| Execução | Até observar a janela | PSS em repouso | CPU em repouso | Processos no grupo |
| --- | ---: | ---: | ---: | ---: |
| ELF direto | 77 ms | 88,6 MiB | 0,00% de um núcleo | 1 |
| AppImage em extração | 86 ms | 91,3 MiB | 0,00% de um núcleo | 2 |

O intervalo curto de CPU capturou um tick em uma das cinco execuções do AppImage. Antes da remoção de símbolos, as medianas de janela e PSS foram 310 ms e 63,8 MiB no ELF, e 265 ms e 66,8 MiB no AppImage. As duas rodadas ocorreram em momentos diferentes, com resultados de tempo e memória variáveis. A redução verificada nesta mudança é no tamanho dos arquivos. Trate as medidas de execução como linhas de base do ambiente.
