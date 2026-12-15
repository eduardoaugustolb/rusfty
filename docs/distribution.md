# Distribuição Windows e macOS

## Windows x86-64 a partir do Linux x86-64

O alvo Rust `x86_64-pc-windows-gnullvm` usa o Universal C Runtime do Windows e um linker LLVM. A sequência abaixo usa o LLVM-MinGW 20261202, confere o SHA-256 publicado para a distribuição UCRT e mantém as ferramentas fora do repositório. [Alvo Windows GNU LLVM do Rust](https://doc.rust-lang.org/rustc/platform-support/windows-gnullvm.html) · [LLVM-MinGW 20261202](https://github.com/mstorsjo/llvm-mingw/releases/tag/20261202)

```bash
(
set -e
rustup target add x86_64-pc-windows-gnullvm
toolchain="$(mktemp -d)"
trap 'rm -rf -- "$toolchain"' EXIT
archive="$toolchain/llvm-mingw.tar.xz"
curl -fsSL https://github.com/mstorsjo/llvm-mingw/releases/download/20261202/llvm-mingw-20261202-ucrt-ubuntu-22.04-x86_64.tar.xz -o "$archive"
printf '%s  %s\n' a6e2251b0e80035795726afe6b8f5be7c095826ff28434188ce18c4b82f0802b "$archive" | sha256sum -c
tar -xJf "$archive" -C "$toolchain"
tools="$toolchain/llvm-mingw-20261202-ucrt-ubuntu-22.04-x86_64/bin"
PATH="$tools:$PATH" \
CC_x86_64_pc_windows_gnullvm="$tools/x86_64-w64-mingw32-clang" \
CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER="$tools/x86_64-w64-mingw32-clang" \
  cargo rustc --release --locked --target x86_64-pc-windows-gnullvm -- -C target-feature=+crt-static
)
```

O executável fica em `target/x86_64-pc-windows-gnullvm/release/rusfty.exe`. Para distribuir com integração de Desktop e Menu Iniciar, coloque também `scripts/install-windows.ps1` e `assets/rusfty.ico` na pasta de distribuição. O executável pode ser iniciado diretamente. O instalador usa o perfil do usuário e pode ser reexecutado para atualizar o executável.

Use `llvm-readobj --file-headers --coff-imports rusfty.exe` para identificar a arquitetura, o subsistema gráfico e as importações do Windows. No alvo GNU LLVM, `+crt-static` elimina a dependência de `libunwind.dll` e preserva os imports das APIs do Windows. A matriz de CI gera um executável com o alvo MSVC em Windows e verifica a cópia instalada e os atalhos após duas execuções do instalador.

O build cruzado produz um PE32+ AMD64 com subsistema gráfico. O primeiro artefato validado tem 7.181.824 bytes e SHA-256 `5493187d75504f215961c93e7c75fa878e5deec1b31549ed6d3bd444335ba8b8`. Sua janela abriu em um prefixo temporário no Wine 11.22 com Xvfb. A execução do instalador e a reprodução de áudio em Windows nativo ainda precisam de validação.

## macOS

Em um host macOS com Rust estável e o SDK instalado, execute `./scripts/package.sh`. O executável Mach-O e o instalador ficam em `dist/`. A matriz de CI confere a arquitetura do Mach-O, instala o bundle em um perfil temporário e valida o plist, o ícone, o binário e o atalho. Para distribuição pública, trate assinatura e notarização como etapas do release.
