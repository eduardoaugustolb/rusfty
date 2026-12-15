# Trabalhando no Rusfty

1. Leia [README.md](README.md) e [docs/architecture.md](docs/architecture.md) antes de alterar interfaces ou formatos de distribuição.
2. Ao investigar o cliente de referência, registre versão ou SHA-256, alvo, caminho relativo, ID de evidência REA e limites em [docs/reference.md](docs/reference.md). Guarde capturas brutas em `.evidence/`. Use entradas sintéticas nos testes.
3. Alterações Rust usam Cargo. Para ferramentas JavaScript ou TypeScript, use Bun para instalar e executar.
4. Antes de entregar, execute `cargo fmt --all -- --check`, `cargo clippy --locked --all-targets -- -D warnings` e `cargo test --locked`. Alterações no empacotamento exigem smoke test em cada sistema afetado.
5. Vincule cada cenário implementado à observação que o motivou ou identifique a decisão como própria do Rusfty. Atualize a matriz quando houver evidência nova.
6. Co-autoria: em todo commit e pull request criado neste repositório, inclua `ivvo <ivvo@eduardoaugusto.com>` como co-autor — `Co-authored-by: ivvo <ivvo@eduardoaugusto.com>` no trailer do commit e na descrição do PR.
7. Pull requests obrigatórios: implementar ou resolver issue sempre em branch própria com pull request para `main` — nunca commitar direto na `main` para trabalho de issue. Após o merge do PR, deletar sempre a branch (local e remota).
