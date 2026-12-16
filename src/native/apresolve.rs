//! Parser/seletor **puros** da resposta do apresolve (issue #16) — **sem rede**.
//!
//! Limite honesto: a resposta real do apresolve **não** foi observada em
//! execução. Só a URL do serviço (`AP_RESOLVE` em `endpoints.rs`) veio de
//! strings do ELF de referência. Nada aqui afirma que algum dos formatos
//! tolerados abaixo é o formato real do serviço: são **hipóteses defensivas
//! de fixture**, na ordem de tentativa documentada em [`parse_candidates`].
//! O fetch real ao `AP_RESOLVE` aguarda observação da própria sessão
//! (etapa 4 de `docs/native-client.md`).
//!
//! O que este módulo entrega é o miolo verificável sem rede:
//!
//! - [`parse_candidates`]: extrai candidatos a access point de um corpo
//!   JSON, tolerando várias formas plausíveis (documentadas como hipóteses).
//! - [`select_ap`]: escolhe o primeiro candidato usável — URL `https://`
//!   com host não vazio, conferido só com `std` (prefixo + fatia do host,
//!   sem dependência nova de URL). Entradas `http`/`wss`/lixo/vazias são
//!   descartadas, não fatais, se houver um válido depois.
//! - [`dealer_url`]: deriva a raiz `wss://<host>` do AP selecionado,
//!   espelhando o formato de `DEALER_WSS` em `endpoints.rs`. O path e o
//!   framing do dealer **não** são conhecidos — nenhuma path é inventada.
//! - [`advance_to_resolved`]: avança `Authenticated` →
//!   `AccessPointResolved` com um AP não vazio, recusando estágio errado.
//!   Não altera `AuthStage::next()`.

use serde_json::Value;

use super::AuthStage;

/// Chaves de AP único (forma a), em ordem de tentativa.
const SINGLE_KEYS: [&str; 4] = ["ap_url", "accesspoint", "accessPoint", "ap"];

/// Chaves de lista de APs (forma b), em ordem de tentativa.
const LIST_KEYS: [&str; 4] = ["ap_url_list", "accessPointList", "aps", "accesspoints"];

/// Campos aceitos em itens-objeto de uma lista (formas b/c), em ordem de
/// tentativa dentro de cada objeto.
const ITEM_KEYS: [&str; 3] = ["url", "ap_url", "accesspoint"];

/// Erros do parser/seletor do apresolve (mensagens em PT-BR).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApresolveError {
    /// O corpo não é JSON válido. `detalhe` é o erro do `serde_json`
    /// (posição/esperado), que não contém o corpo nem segredo nenhum.
    Decode { detalhe: String },
    /// JSON válido (ou lista reconhecida vazia/só com entradas vazias),
    /// mas nenhuma forma tolerada produziu candidato. Distinto de
    /// [`Self::Decode`]: o JSON parseou, só não veio AP nele.
    NoCandidates,
    /// Havia candidatos (ou o AP informado), mas nenhum é um
    /// `https://` com host utilizável — ou o AP está vazio.
    NoUsableAccessPoint,
    /// O avanço para `AccessPointResolved` só é aceito a partir de
    /// [`AuthStage::Authenticated`].
    WrongStage {
        esperado: AuthStage,
        atual: AuthStage,
    },
}

impl std::fmt::Display for ApresolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Decode { detalhe } => {
                write!(f, "resposta do apresolve não é JSON válido: {detalhe}")
            }
            Self::NoCandidates => {
                write!(f, "resposta do apresolve sem candidatos a access point")
            }
            Self::NoUsableAccessPoint => {
                write!(f, "nenhum access point utilizável na resposta do apresolve")
            }
            Self::WrongStage { esperado, atual } => write!(
                f,
                "estágio inválido para resolver o access point: esperado {esperado:?}, atual {atual:?}"
            ),
        }
    }
}

impl std::error::Error for ApresolveError {}

/// Extrai o host de um candidato `https://`.
/// Válido só quando o candidato trimado:
/// - começa exatamente com `https://` (logo `http`/`wss`/qualquer outro
///   esquema é rejeitado — comparação simples, só `std`);
///
/// - não contém whitespace em lugar nenhum (lixo com espaço cai fora);
/// - tem host não vazio: a fatia entre `https://` e o próximo `/`, `?`
///   ou `#` (ou o fim, se nenhum aparecer).
///
/// A fatia devolvida inclui a porta quando presente (`host:porta`) —
/// decisão explícita, sem normalizar nada (ver [`dealer_url`]).
fn https_host(candidato: &str) -> Option<&str> {
    let limpo = candidato.trim();
    if limpo.chars().any(char::is_whitespace) {
        return None;
    }
    let resto = limpo.strip_prefix("https://")?;
    let fim = resto.find(['/', '?', '#']).unwrap_or(resto.len());
    let host = &resto[..fim];
    if host.is_empty() {
        return None;
    }
    Some(host)
}

/// Extrai candidatos de um item de lista: string não vazia (trimada) ou
/// objeto com o primeiro campo string não vazio entre [`ITEM_KEYS`].
/// Qualquer outra forma (número, nulo, booleano, array, objeto sem os
/// campos) rende `None` e o item é simplesmente omitido.
fn candidate_from_item(item: &Value) -> Option<String> {
    match item {
        Value::String(s) => {
            let limpo = s.trim();
            (!limpo.is_empty()).then(|| limpo.to_string())
        }
        Value::Object(objeto) => ITEM_KEYS.iter().find_map(|chave| {
            objeto
                .get(*chave)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        }),
        _ => None,
    }
}

/// Extrai os candidatos de um array JSON, na ordem do documento,
/// descartando itens sem candidato (ver [`candidate_from_item`]).
fn candidates_from_array(items: &[Value]) -> Vec<String> {
    items.iter().filter_map(candidate_from_item).collect()
}

/// Faz o parse puro do corpo da resposta do apresolve em candidatos,
/// na ordem em que aparecem (nunca embaralha).
///
/// **Hipóteses defensivas de fixture** — o formato real não foi
/// observado; as formas são tentadas NESTA ordem e a primeira que
/// produzir pelo menos um candidato vence:
///
/// a. objeto com chave de AP único: qualquer uma de `ap_url`,
///    `accesspoint`, `accessPoint`, `ap` com valor string (trimada;
///    string vazia ou valor não-string não contam como forma);
/// b. objeto com lista: qualquer uma de `ap_url_list`,
///    `accessPointList`, `aps`, `accesspoints` com array de strings
///    — e, se os itens forem objetos com campo `url`, `ap_url` ou
///    `accesspoint` (nesta ordem dentro do objeto), aceita esse campo;
///    itens sem candidato são omitidos, os demais ficam na ordem;
/// c. array no topo de strings (ou de objetos como em b).
///
/// JSON inválido → [`ApresolveError::Decode`]. JSON válido sem forma
/// reconhecida, lista vazia ou só entradas vazias/omitidas →
/// [`ApresolveError::NoCandidates`] (distinto de `Decode`).
pub fn parse_candidates(body: &str) -> Result<Vec<String>, ApresolveError> {
    let valor: Value = serde_json::from_str(body).map_err(|e| ApresolveError::Decode {
        detalhe: e.to_string(),
    })?;
    if let Some(candidatos) = try_forms(&valor) {
        return Ok(candidatos);
    }
    Err(ApresolveError::NoCandidates)
}

/// Tenta as formas a → b → c sobre um `Value` já parseado; `Some` só
/// quando alguma produz pelo menos um candidato.
fn try_forms(valor: &Value) -> Option<Vec<String>> {
    match valor {
        Value::Object(objeto) => {
            // a. AP único: primeira chave conhecida com string não vazia.
            for chave in SINGLE_KEYS {
                if let Some(ap) = objeto
                    .get(chave)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(vec![ap.to_string()]);
                }
            }
            // b. Lista conhecida: primeiro array que rende candidato.
            for chave in LIST_KEYS {
                if let Some(items) = objeto.get(chave).and_then(Value::as_array) {
                    let candidatos = candidates_from_array(items);
                    if !candidatos.is_empty() {
                        return Some(candidatos);
                    }
                }
            }
            None
        }
        // c. Array no topo (strings ou objetos como em b).
        Value::Array(items) => {
            let candidatos = candidates_from_array(items);
            (!candidatos.is_empty()).then_some(candidatos)
        }
        _ => None,
    }
}

/// Seleciona o primeiro candidato usável, na ordem dada: URL `https://`
/// com host não vazio (ver `https_host`). Candidatos `http`/`wss`/
/// `websocket`, vazios, só com whitespace ou lixo são **descartados** —
/// não são erro fatal se houver um válido depois.
///
/// O candidato é devolvido como veio, sem normalizar path/query —
/// só o trim das bordas. Nenhum válido (inclusive lista vazia) →
/// [`ApresolveError::NoUsableAccessPoint`].
pub fn select_ap(candidates: &[String]) -> Result<String, ApresolveError> {
    for candidato in candidates {
        if https_host(candidato).is_some() {
            return Ok(candidato.trim().to_string());
        }
    }
    Err(ApresolveError::NoUsableAccessPoint)
}

/// Deriva a URL do dealer a partir do AP selecionado: `wss://<host>`,
/// com a **mesma** extração de host da seleção (prefixo `https://`,
/// host até o próximo `/`, `?` ou `#`). AP inválido → `None`.
///
/// A porta é **preservada** exatamente como veio no AP — o host
/// extraído é a fatia `host[:porta]`, sem remover nem completar porta
/// alguma: `https://ap-foo.spotify.com:443/v2` deriva
/// `wss://ap-foo.spotify.com:443`.
///
/// Limite honesto: o path e o framing do dealer **não** são conhecidos
/// (não foram observados); isto devolve só a raiz `wss://`, espelhando
/// `DEALER_WSS` de `endpoints.rs`, sem inventar path nenhum.
pub fn dealer_url(ap: &str) -> Option<String> {
    let host = https_host(ap)?;
    Some(format!("wss://{host}"))
}

/// Avança `Authenticated` → [`AuthStage::AccessPointResolved`] quando o
/// AP selecionado (saída de [`select_ap`]) não está vazio.
///
/// Recusa em erro tipado: estágio diferente de `Authenticated`
/// ([`ApresolveError::WrongStage`]) e AP vazio/só-whitespace
/// ([`ApresolveError::NoUsableAccessPoint`]). A conferência é só de
/// estágio + não-vazio — quem garante que o AP é um `https` usável é o
/// chamador via `select_ap` antes. Não altera `AuthStage::next()`.
pub fn advance_to_resolved(stage: AuthStage, ap: &str) -> Result<AuthStage, ApresolveError> {
    if stage != AuthStage::Authenticated {
        return Err(ApresolveError::WrongStage {
            esperado: AuthStage::Authenticated,
            atual: stage,
        });
    }
    if ap.trim().is_empty() {
        return Err(ApresolveError::NoUsableAccessPoint);
    }
    Ok(AuthStage::AccessPointResolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_forma_a_objeto_com_chave_unica() {
        for (chave, corpo) in [
            ("ap_url", r#"{"ap_url":"https://ap-a.example/v2"}"#),
            (
                "accesspoint",
                r#"{"accesspoint":"https://ap-a.example/v2"}"#,
            ),
            (
                "accessPoint",
                r#"{"accessPoint":"https://ap-a.example/v2"}"#,
            ),
            ("ap", r#"{"ap":"https://ap-a.example/v2"}"#),
        ] {
            assert_eq!(
                parse_candidates(corpo),
                Ok(vec!["https://ap-a.example/v2".to_string()]),
                "chave {chave}"
            );
        }
        // String vazia na forma a não conta como forma reconhecida.
        assert_eq!(
            parse_candidates(r#"{"ap_url":"  "}"#),
            Err(ApresolveError::NoCandidates)
        );
        // Valor não-string na forma a também não conta.
        assert_eq!(
            parse_candidates(r#"{"ap_url":42}"#),
            Err(ApresolveError::NoCandidates)
        );
    }

    #[test]
    fn parse_forma_b_objeto_com_lista() {
        for corpo in [
            r#"{"ap_url_list":["https://ap-1.example","https://ap-2.example"]}"#,
            r#"{"accessPointList":["https://ap-1.example","https://ap-2.example"]}"#,
            r#"{"aps":["https://ap-1.example","https://ap-2.example"]}"#,
            r#"{"accesspoints":["https://ap-1.example","https://ap-2.example"]}"#,
        ] {
            assert_eq!(
                parse_candidates(corpo),
                Ok(vec![
                    "https://ap-1.example".to_string(),
                    "https://ap-2.example".to_string(),
                ]),
                "corpo {corpo}"
            );
        }
    }

    #[test]
    fn parse_forma_b_itens_objeto_com_campo_de_url() {
        // Itens-objeto: aceita url/ap_url/accesspoint (nesta ordem no objeto).
        assert_eq!(
            parse_candidates(
                r#"{"aps":[{"url":"https://ap-1.example"},{"ap_url":"https://ap-2.example"},{"accesspoint":"https://ap-3.example"}]}"#
            ),
            Ok(vec![
                "https://ap-1.example".to_string(),
                "https://ap-2.example".to_string(),
                "https://ap-3.example".to_string(),
            ])
        );
        // Objeto com vários campos conhecidos: vence o primeiro da ordem.
        assert_eq!(
            parse_candidates(
                r#"{"aps":[{"accesspoint":"https://terceiro.example","url":"https://primeiro.example"}]}"#
            ),
            Ok(vec!["https://primeiro.example".to_string()])
        );
        // Mistura string/objeto/não-candidato: omitidos não quebram a ordem.
        assert_eq!(
            parse_candidates(
                r#"{"aps":["https://ap-1.example",42,null,{"url":"https://ap-2.example"},{"outro":"x"},"  "]}"#
            ),
            Ok(vec![
                "https://ap-1.example".to_string(),
                "https://ap-2.example".to_string(),
            ])
        );
    }

    #[test]
    fn parse_forma_c_array_no_topo() {
        assert_eq!(
            parse_candidates(r#"["https://ap-1.example","https://ap-2.example"]"#),
            Ok(vec![
                "https://ap-1.example".to_string(),
                "https://ap-2.example".to_string(),
            ])
        );
        assert_eq!(
            parse_candidates(r#"[{"url":"https://ap-1.example"},"https://ap-2.example"]"#),
            Ok(vec![
                "https://ap-1.example".to_string(),
                "https://ap-2.example".to_string(),
            ])
        );
    }

    #[test]
    fn parse_preserva_ordem_e_select_pula_http_para_o_valido() {
        // Ordem do documento preservada no parse (http primeiro, válido depois).
        let candidatos =
            parse_candidates(r#"{"aps":["http://ap-1.example","https://ap-2.example/v2?x=1"]}"#)
                .unwrap();
        assert_eq!(
            candidatos,
            vec![
                "http://ap-1.example".to_string(),
                "https://ap-2.example/v2?x=1".to_string(),
            ]
        );
        // O seletor descarta o http e escolhe o segundo, como veio.
        assert_eq!(
            select_ap(&candidatos),
            Ok("https://ap-2.example/v2?x=1".to_string())
        );
        // Forma a vence a forma b quando as duas estão no documento.
        assert_eq!(
            parse_candidates(
                r#"{"aps":["https://da-lista.example"],"ap_url":"https://do-ap.example"}"#
            ),
            Ok(vec!["https://do-ap.example".to_string()])
        );
    }

    #[test]
    fn parse_json_invalido_e_decode_e_sem_forma_e_no_candidates() {
        // JSON inválido -> Decode (distinto de NoCandidates).
        for corpo in ["", "não-json", "{", r#"{"aps":["#] {
            assert!(
                matches!(parse_candidates(corpo), Err(ApresolveError::Decode { .. })),
                "deveria ser Decode: {corpo:?}"
            );
        }
        // JSON válido sem forma conhecida -> NoCandidates.
        for corpo in [
            r#"{"foo":1}"#,
            r#"{"ap_url_list":[]}"#,
            r#"[]"#,
            r#"["","  "]"#,
            r#"{"aps":[42,null]}"#,
            r#""https://ap-solta.example""#,
            "42",
            "null",
        ] {
            assert_eq!(
                parse_candidates(corpo),
                Err(ApresolveError::NoCandidates),
                "deveria ser NoCandidates: {corpo}"
            );
        }
    }

    #[test]
    fn select_ap_rejeita_sem_validos_e_aceita_o_primeiro_https() {
        // Só http -> NoUsableAccessPoint.
        assert_eq!(
            select_ap(&["http://ap-1.example".to_string()]),
            Err(ApresolveError::NoUsableAccessPoint)
        );
        // Lista vazia e entradas vazias.
        assert_eq!(select_ap(&[]), Err(ApresolveError::NoUsableAccessPoint));
        assert_eq!(
            select_ap(&["".to_string(), "   ".to_string()]),
            Err(ApresolveError::NoUsableAccessPoint)
        );
        // wss/websocket/lixo são descartados; válido depois vence.
        assert_eq!(
            select_ap(&[
                "wss://ap-1.example".to_string(),
                "lixo qualquer".to_string(),
                "https://ap-2.example".to_string(),
            ]),
            Ok("https://ap-2.example".to_string())
        );
    }

    #[test]
    fn select_ap_trim_preserva_path_e_query_e_exige_host() {
        // Whitespace das bordas trimado; path/query preservados como vieram.
        assert_eq!(
            select_ap(&["  https://ap-1.example/v2/mapa?x=1&y=2  ".to_string()]),
            Ok("https://ap-1.example/v2/mapa?x=1&y=2".to_string())
        );
        // https sem host é rejeitado, mesmo com path.
        for candidato in ["https:///path", "https://", "https://?q=1"] {
            assert_eq!(
                select_ap(&[candidato.to_string()]),
                Err(ApresolveError::NoUsableAccessPoint),
                "deveria rejeitar: {candidato:?}"
            );
        }
        // Esquema em caixa alta não casa com o prefixo exigido.
        assert_eq!(
            select_ap(&["HTTPS://ap-1.example".to_string()]),
            Err(ApresolveError::NoUsableAccessPoint)
        );
        // Host sem path é válido.
        assert_eq!(
            select_ap(&["https://ap-1.example".to_string()]),
            Ok("https://ap-1.example".to_string())
        );
    }

    #[test]
    fn dealer_url_preserva_porta_e_recusa_invalido() {
        // Decisão explícita e testada: a porta é preservada como veio.
        assert_eq!(
            dealer_url("https://ap-foo.spotify.com:443/v2"),
            Some("wss://ap-foo.spotify.com:443".to_string())
        );
        assert_eq!(
            dealer_url("https://ap-foo.example"),
            Some("wss://ap-foo.example".to_string())
        );
        // Path/query não entram na raiz wss derivada.
        assert_eq!(
            dealer_url("https://ap-foo.example/v2?x=1#frag"),
            Some("wss://ap-foo.example".to_string())
        );
        // AP inválido/não-https -> None (nunca uma URL chutada).
        for ap in [
            "",
            "   ",
            "http://ap-1.example",
            "wss://ap-1.example",
            "https:///path",
            "lixo",
        ] {
            assert_eq!(dealer_url(ap), None, "deveria ser None: {ap:?}");
        }
    }

    #[test]
    fn advance_to_resolved_so_avanca_de_authenticated_com_ap() {
        assert_eq!(
            advance_to_resolved(AuthStage::Authenticated, "https://ap-1.example"),
            Ok(AuthStage::AccessPointResolved)
        );
        // Estágio errado -> WrongStage (esperado/atual no erro).
        for stage in [
            AuthStage::Initial,
            AuthStage::ClientTokenChallenge,
            AuthStage::ClientTokenGranted,
            AuthStage::Login5Submit,
            AuthStage::AccessPointResolved,
            AuthStage::DealerConnected,
        ] {
            assert_eq!(
                advance_to_resolved(stage, "https://ap-1.example"),
                Err(ApresolveError::WrongStage {
                    esperado: AuthStage::Authenticated,
                    atual: stage,
                }),
                "estágio {stage:?} não deveria avançar"
            );
        }
        // AP vazio/só-whitespace -> erro, mesmo de Authenticated.
        for ap in ["", "   "] {
            assert_eq!(
                advance_to_resolved(AuthStage::Authenticated, ap),
                Err(ApresolveError::NoUsableAccessPoint),
                "AP {ap:?} não deveria avançar"
            );
        }
    }

    #[test]
    fn mensagens_de_erro_sao_em_pt_br_todas() {
        // As mensagens são a interface com o usuário final; trava que
        // nenhuma variante ficou com texto vazio/placeholder.
        let erros = [
            ApresolveError::Decode {
                detalhe: "detalhe de teste".into(),
            },
            ApresolveError::NoCandidates,
            ApresolveError::NoUsableAccessPoint,
            ApresolveError::WrongStage {
                esperado: AuthStage::Authenticated,
                atual: AuthStage::Initial,
            },
        ];
        for erro in &erros {
            let msg = erro.to_string();
            assert!(msg.len() > 10, "mensagem curta demais: {msg:?}");
        }
    }
}
