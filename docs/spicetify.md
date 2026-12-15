# Compatibilidade com Spicetify

O [Spicetify](https://spicetify.app/#install) (`curl -fsSL
https://raw.githubusercontent.com/spicetify/cli/main/install.sh | sh`)
customiza o **Spotify oficial** aplicando patches na sua XPUI: temas
(`color.ini` + `user.css`), extensões JS e custom apps JS injetados no
renderer CEF, e um CLI (`backup`, `apply`, `restore`, marketplace) que
opera sobre `Apps/xpui.spa`.

O Rusfty é um hospedeiro nativo egui: não tem DOM, não tem CEF, não tem
`xpui.spa`. Portanto a compatibilidade é total na superfície
declarativa (config + cores de tema, lidas dos mesmos caminhos) e
explicitamente impossível na superfície JavaScript. Fingir o contrário
seria quebrar silenciosamente toda extensão existente.

## Matriz

| Superfície | Suporte | Implementação |
| --- | --- | --- |
| Diretório de config (`SPICETIFY_DIR`, `$XDG_CONFIG_HOME/spicetify`, `~/.config/spicetify`; `%APPDATA%\spicetify` no Windows) | ✅ | `spicetify::spicetify_dir` |
| `config.ini`: `current_theme`, `color_scheme`, `inject_css`, `replace_colors`, `spotify_path` | ✅ | `spicetify::parse_config` (inclui a codificação de listas `=|=|=` do CLI) |
| Tema: `Themes/<nome>/color.ini`, schemes nomeados | ✅ | `parse_color_ini` → `apply_theme` sobre `egui::Visuals` (main→panel, text→override, subtext→weak, sidebar→faint, button→selection, button-active→selection stroke, card→code bg, shadow→window shadow, notification-error→error fg) |
| Tema ativo aplicado na abertura quando `replace_colors = 1` | ✅ | `main.rs` carrega via `spicetify::load_theme`; ausência de install é estado normal (tema escuro padrão) |
| Inventário de `Themes/`, `Extensions/*.js`, `CustomApps/` | ✅ (leitura) | `spicetify::inventory` |
| Tema: `user.css` (variáveis) | ⚠️ Parcial | `parse_user_css_vars` extrai `--spice-*` (`#hex`, `rgb()`, tripletos `--spice-rgb-*`) e aplica sobre o `color.ini` — só quando `inject_css = 1`, como no oficial. Regras por classe não têm alvo em egui |
| Extensões JS (`Spicetify.Player`, `CosmosAsync`, `Platform`…) | ⚠️ Ports manuais | Sem renderer não executamos JS de terceiros. Em vez disso, portamos manualmente a lógica das extensões simples de API pública (`src/spicetify/extensions.rs`): **Keyboard Shortcuts** (espaço/setas/volume/mudo/tela cheia/copiar faixa) e **Auto-Skip** de faixas <30s, com toggles na sidebar. As demais são inventariadas, nunca executadas nem fingidas |
| Custom Apps (JS+HTML+CSS como rota) | ❌ | Idem. Rotas equivalentes são nativas (`src/main.rs`) |
| Marketplace e `spicetify apply/backup/restore` contra o Rusfty | ❌ | O CLI faz patch em `xpui.spa` do Spotify oficial; o Rusfty não distribui esse artefato |

## Uso

Com um Spicetify instalado e um tema configurado com `replace_colors`,
o Rusfty abre já com as cores do tema. Para apontar para um diretório
alternativo (ex.: fixture), defina `SPICETIFY_DIR=/caminho/do/diretório`.

O restante da compatibilidade está registrado como trabalho futuro na
issue #6 — incluindo qualquer decisão sobre um hospedeiro DOM opcional,
que mudaria o perfil de peso do binário e precisa de decisão explícita.
