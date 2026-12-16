//! Solver HashCash puro do clienttoken (issue #15) — **sem rede**.
//!
//! Limite honesto: o formato real do payload do clienttoken **não** foi
//! observado em execução. Os nomes `HashCash`, `ClientSecretHMAC` e
//! `EvaluateJS` vêm apenas de strings do ELF de referência (ver
//! `docs/reference.md` e `endpoints.rs`); nada aqui afirma que o formato
//! sintético abaixo é o formato real do serviço. O POST ao endpoint
//! `CLIENT_TOKEN` e o formato real do desafio seguem pendentes de
//! observação da própria sessão (etapa 2 de `docs/native-client.md`).
//!
//! O que este módulo entrega é o miolo verificável:
//!
//! - **Formato sintético de fixture** (convenção local de teste, não do
//!   serviço): texto `hashcash:<bits>:<header>`, onde `<bits>` é a
//!   dificuldade (quantidade de bits zero à esquerda pedidos) e `<header>`
//!   é o resto da string após o segundo `:`, preservado como veio (pode
//!   conter `:`). Justificativa: um único campo de texto legível, com a
//!   dificuldade explícita antes do header, é o mínimo que um parser de
//!   teste precisa exercitar sem inventar um schema binário.
//! - **HashCash padrão**: procurar um nonce decimal (contador a partir de
//!   0) tal que `SHA-1("{header}:{nonce}")` tenha pelo menos `<bits>` bits
//!   zero à esquerda, contando bits a partir do bit mais significativo do
//!   primeiro byte (não só bytes zerados).
//! - **Máquina de estágio mínima** sobre o solver:
//!   `ClientTokenChallenge` → (nonce válido) → `ClientTokenGranted`, com
//!   TTL e relógio injetados por parâmetro (sem relógio escondido).
//!
//! Desafios `Hmac`/`EvaluateJs`/`Unknown` retornam erro explícito
//! [`ClientTokenError::UnsupportedChallenge`]: este módulo nunca chuta
//! uma resposta para um tipo que não implementa.

use sha1::{Digest, Sha1};

use super::AuthStage;

/// Dificuldade máxima aceita pelo parser sintético. Acima disso o
/// desafio é rejeitado como formato inválido (nada de bits absurdos).
pub const MAX_BITS: u32 = 64;

/// Prefixo obrigatório do formato sintético de fixture.
const FORMATO_PREFIXO: &str = "hashcash";

/// Um desafio HashCash sintético: `hashcash:<bits>:<header>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Challenge {
    pub header: String,
    pub bits: u32,
}

impl Challenge {
    /// Faz o parse do formato sintético de fixture documentado no módulo.
    ///
    /// Rejeita prefixo errado, bits não numérico ou acima de
    /// [`MAX_BITS`], e header vazio.
    pub fn parse(raw: &str) -> Result<Self, ClientTokenError> {
        let texto = raw.trim();
        let mut partes = texto.splitn(3, ':');
        let prefixo = partes.next().unwrap_or_default();
        if prefixo != FORMATO_PREFIXO {
            return Err(ClientTokenError::FormatoInvalido {
                detalhe: format!(
                    "prefixo \"{prefixo}\" inválido; o formato sintético de fixture exige \"{FORMATO_PREFIXO}:<bits>:<header>\""
                ),
            });
        }
        let bits_txt = partes
            .next()
            .ok_or_else(|| ClientTokenError::FormatoInvalido {
                detalhe: "faltam os campos <bits> e <header> após o prefixo".into(),
            })?;
        let bits: u32 = bits_txt
            .trim()
            .parse()
            .map_err(|_| ClientTokenError::FormatoInvalido {
                detalhe: format!("bits \"{}\" não é um inteiro válido", bits_txt.trim()),
            })?;
        if bits > MAX_BITS {
            return Err(ClientTokenError::FormatoInvalido {
                detalhe: format!("bits {bits} acima do limite de {MAX_BITS}"),
            });
        }
        let header = partes
            .next()
            .ok_or_else(|| ClientTokenError::FormatoInvalido {
                detalhe: "falta o campo <header> após os bits".into(),
            })?
            .trim()
            .to_string();
        if header.is_empty() {
            return Err(ClientTokenError::FormatoInvalido {
                detalhe: "header vazio".into(),
            });
        }
        Ok(Self { header, bits })
    }
}

/// Um nonce encontrado para um [`Challenge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SolvedChallenge {
    pub header: String,
    pub nonce: u64,
    pub bits: u32,
}

impl SolvedChallenge {
    /// A resposta sintética `"{header}:{nonce}"` (só para fixtures/testes;
    /// não é o payload real do serviço).
    pub fn resposta(&self) -> String {
        format!("{}:{}", self.header, self.nonce)
    }

    /// Re-hasheia a resposta e confere a dificuldade pedida.
    pub fn is_valid(&self) -> bool {
        verify(
            &Challenge {
                header: self.header.clone(),
                bits: self.bits,
            },
            self.nonce,
        )
    }
}

/// Tipo de desafio do clienttoken.
///
/// Os três primeiros nomes vêm das strings do ELF de referência
/// (`HashCash`, `ClientSecretHMAC`, `EvaluateJS`); `Unknown` cobre
/// qualquer outro valor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChallengeKind {
    HashCash,
    Hmac,
    EvaluateJs,
    Unknown,
}

impl std::fmt::Display for ChallengeKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let nome = match self {
            Self::HashCash => "HashCash",
            Self::Hmac => "HMAC",
            Self::EvaluateJs => "EvaluateJS",
            Self::Unknown => "desconhecido",
        };
        f.write_str(nome)
    }
}

/// Classifica o nome bruto de um tipo de desafio.
///
/// Aceita os nomes observados no ELF (`HashCash`, `ClientSecretHMAC`,
/// `EvaluateJS`) e os aliases em caixa alta/separadores (`HASHCASH`,
/// `HMAC`, `EVALUATE_JS`): a comparação ignora caixa, espaços, `_` e `-`.
/// Qualquer outro valor é [`ChallengeKind::Unknown`].
pub fn classify(raw_kind: &str) -> ChallengeKind {
    let normalizado: String = raw_kind
        .trim()
        .chars()
        .filter(|c| !matches!(c, '_' | '-' | ' '))
        .collect::<String>()
        .to_uppercase();
    match normalizado.as_str() {
        "HASHCASH" => ChallengeKind::HashCash,
        "HMAC" | "CLIENTSECRETHMAC" | "SECRETHMAC" => ChallengeKind::Hmac,
        "EVALUATEJS" => ChallengeKind::EvaluateJs,
        _ => ChallengeKind::Unknown,
    }
}

/// Erros do solver/máquina de estágio do clienttoken (mensagens em PT-BR).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientTokenError {
    /// O texto do desafio sintético não segue
    /// `hashcash:<bits>:<header>` (prefixo errado, bits inválido ou acima
    /// do limite, header vazio).
    FormatoInvalido { detalhe: String },
    /// O limite de tentativas estourou sem encontrar nonce válido.
    /// `attempts` é exatamente o `max_attempts` pedido (0 inclusive:
    /// erro imediato, sem tentar nenhum nonce).
    Exhausted { attempts: u64 },
    /// Tipo de desafio não implementado neste módulo (HMAC, EvaluateJS
    /// ou desconhecido): nunca chutamos uma resposta.
    UnsupportedChallenge { kind: ChallengeKind },
    /// O nonce não satisfaz a dificuldade (re-hash conferido por
    /// [`verify`]); a concessão é recusada e o estágio não avança.
    NonceInvalido,
    /// A concessão só é aceita a partir de
    /// [`AuthStage::ClientTokenChallenge`].
    EstagioInvalido {
        esperado: AuthStage,
        atual: AuthStage,
    },
}

impl std::fmt::Display for ClientTokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FormatoInvalido { detalhe } => {
                write!(f, "desafio clienttoken inválido: {detalhe}")
            }
            Self::Exhausted { attempts } => write!(
                f,
                "solver HashCash estourou o limite de {attempts} tentativas sem encontrar nonce válido"
            ),
            Self::UnsupportedChallenge { kind } => write!(
                f,
                "desafio clienttoken do tipo {kind} não implementado (só HashCash puro está entregue)"
            ),
            Self::NonceInvalido => {
                write!(
                    f,
                    "nonce do desafio clienttoken não confere com a dificuldade"
                )
            }
            Self::EstagioInvalido { esperado, atual } => write!(
                f,
                "estágio inválido para conceder o clienttoken: esperado {esperado:?}, atual {atual:?}"
            ),
        }
    }
}

impl std::error::Error for ClientTokenError {}

/// Conta os bits zero à esquerda de um digest SHA-1 a partir do bit mais
/// significativo do primeiro byte (bits de verdade, não só bytes zerados).
fn leading_zero_bits(digest: &[u8]) -> u32 {
    let mut zeros: u32 = 0;
    for byte in digest {
        if *byte == 0 {
            zeros += 8;
        } else {
            zeros += byte.leading_zeros();
            break;
        }
    }
    zeros
}

/// SHA-1 de `"{header}:{nonce}"`.
fn hash_resposta(header: &str, nonce: u64) -> [u8; 20] {
    let mut hasher = Sha1::new();
    hasher.update(format!("{header}:{nonce}").as_bytes());
    hasher.finalize().into()
}

/// Confere um nonce re-hasheando `"{header}:{nonce}"` e contando os bits
/// zero à esquerda. É a conferência independente que os testes (e o
/// [`grant`]) usam para não confiar no solver.
pub fn verify(challenge: &Challenge, nonce: u64) -> bool {
    leading_zero_bits(&hash_resposta(&challenge.header, nonce)) >= challenge.bits
}

/// Procura o primeiro nonce (a partir de 0) cuja resposta
/// `"{header}:{nonce}"` tenha pelo menos `challenge.bits` bits zero à
/// esquerda no SHA-1.
///
/// Nunca entra em loop infinito: testa no máximo `max_attempts` nonces
/// (`0`, `1`, …, `max_attempts - 1`) e, se nenhum servir, retorna
/// [`ClientTokenError::Exhausted`] com `attempts == max_attempts`.
/// `max_attempts == 0` é erro imediato.
pub fn solve(
    challenge: &Challenge,
    max_attempts: u64,
) -> Result<SolvedChallenge, ClientTokenError> {
    for nonce in 0..max_attempts {
        if leading_zero_bits(&hash_resposta(&challenge.header, nonce)) >= challenge.bits {
            return Ok(SolvedChallenge {
                header: challenge.header.clone(),
                nonce,
                bits: challenge.bits,
            });
        }
    }
    Err(ClientTokenError::Exhausted {
        attempts: max_attempts,
    })
}

/// Resolve um desafio pelo seu tipo bruto: `HashCash` faz o parse do
/// formato sintético e roda o [`solve`]; `Hmac`, `EvaluateJs` e
/// `Unknown` retornam [`ClientTokenError::UnsupportedChallenge`] sem
/// tentar adivinhar resposta nenhuma.
pub fn solve_any(
    kind: ChallengeKind,
    raw: &str,
    max_attempts: u64,
) -> Result<SolvedChallenge, ClientTokenError> {
    match kind {
        ChallengeKind::HashCash => solve(&Challenge::parse(raw)?, max_attempts),
        outro => Err(ClientTokenError::UnsupportedChallenge { kind: outro }),
    }
}

/// Um clienttoken concedido sobre um [`SolvedChallenge`] **já validado**,
/// com emissão/expiração em relógio injetado (`u64`, unidade do chamador —
/// tipicamente segundos desde alguma época).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientToken {
    pub solved: SolvedChallenge,
    pub granted_at: u64,
    pub ttl_secs: u64,
}

impl ClientToken {
    /// `true` quando `now >= granted_at + ttl_secs` (com saturação em
    /// caso de overflow). Com `ttl_secs == 0`, expira já na emissão.
    pub fn is_expired(&self, now: u64) -> bool {
        now >= self.granted_at.saturating_add(self.ttl_secs)
    }
}

/// Concede o clienttoken e avança o estágio para
/// [`AuthStage::ClientTokenGranted`].
///
/// Só aceita `stage == ClientTokenChallenge`; qualquer outro estágio é
/// [`ClientTokenError::EstagioInvalido`]. Antes de conceder, re-valida o
/// nonce com [`verify`]: nonce inválido é
/// [`ClientTokenError::NonceInvalido`] e nada é concedido (o chamador
/// mantém o estágio atual — a função não devolve estágio novo em erro).
pub fn grant(
    stage: AuthStage,
    solved: &SolvedChallenge,
    now: u64,
    ttl_secs: u64,
) -> Result<(ClientToken, AuthStage), ClientTokenError> {
    if stage != AuthStage::ClientTokenChallenge {
        return Err(ClientTokenError::EstagioInvalido {
            esperado: AuthStage::ClientTokenChallenge,
            atual: stage,
        });
    }
    if !solved.is_valid() {
        return Err(ClientTokenError::NonceInvalido);
    }
    Ok((
        ClientToken {
            solved: solved.clone(),
            granted_at: now,
            ttl_secs,
        },
        AuthStage::ClientTokenGranted,
    ))
}

/// Se o token estiver expirado **e** o estágio for
/// [`AuthStage::ClientTokenGranted`], o fluxo volta a
/// [`AuthStage::ClientTokenChallenge`] (um novo desafio precisa ser
/// resolvido). Em qualquer outro caso, `None` (estágio inalterado).
pub fn expired_back(stage: AuthStage, token: &ClientToken, now: u64) -> Option<AuthStage> {
    if stage == AuthStage::ClientTokenGranted && token.is_expired(now) {
        Some(AuthStage::ClientTokenChallenge)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Contagem de bits zero à esquerda escrita **para o teste**, sem
    /// chamar o `leading_zero_bits` do solver: percorre o digest
    /// recomputado e conta bit a bit (do mais significativo em diante).
    fn zeros_independentes(header: &str, nonce: u64) -> u32 {
        let digest = Sha1::digest(format!("{header}:{nonce}").as_bytes());
        let mut zeros = 0u32;
        'bytes: for byte in digest.iter() {
            for i in (0..8).rev() {
                if (byte >> i) & 1 == 0 {
                    zeros += 1;
                } else {
                    break 'bytes;
                }
            }
        }
        zeros
    }

    /// Um nonce que **não** satisfaz `bits` para o header, achado pela
    /// contagem independente (nunca pelo solver).
    fn nonce_invalido(header: &str, bits: u32, a_partir_de: u64) -> u64 {
        let mut nonce = a_partir_de;
        while zeros_independentes(header, nonce) >= bits {
            nonce += 1;
        }
        nonce
    }

    #[test]
    fn parse_aceita_formato_sintetico_documentado() {
        let c = Challenge::parse("hashcash:12:teste-rusfty-15").unwrap();
        assert_eq!(c.header, "teste-rusfty-15");
        assert_eq!(c.bits, 12);
        // O header é o resto após o segundo ':' e pode conter ':'.
        let c2 = Challenge::parse("hashcash:9:a:b:c").unwrap();
        assert_eq!(c2.header, "a:b:c");
        assert_eq!(c2.bits, 9);
        // bits no limite e dificuldade zero são aceitos.
        assert_eq!(Challenge::parse("hashcash:64:x").unwrap().bits, 64);
        assert_eq!(Challenge::parse("hashcash:0:x").unwrap().bits, 0);
    }

    #[test]
    fn parse_rejeita_prefixo_errado_bits_absurdo_e_header_vazio() {
        for raw in [
            "spotify:12:abc",
            "hashcashx:12:abc",
            "HASHCASH:12:abc",
            "",
            "hashcash",
            "hashcash:12",
        ] {
            assert!(
                matches!(
                    Challenge::parse(raw),
                    Err(ClientTokenError::FormatoInvalido { .. })
                ),
                "deveria rejeitar: {raw:?}"
            );
        }
        for raw in ["hashcash:65:abc", "hashcash:999:abc"] {
            assert!(
                matches!(
                    Challenge::parse(raw),
                    Err(ClientTokenError::FormatoInvalido { .. })
                ),
                "bits acima de {MAX_BITS} deveria rejeitar: {raw:?}"
            );
        }
        for raw in ["hashcash:doze:abc", "hashcash::abc", "hashcash:-1:abc"] {
            assert!(
                matches!(
                    Challenge::parse(raw),
                    Err(ClientTokenError::FormatoInvalido { .. })
                ),
                "bits não numérico deveria rejeitar: {raw:?}"
            );
        }
        for raw in ["hashcash:12:", "hashcash:12:   "] {
            assert!(
                matches!(
                    Challenge::parse(raw),
                    Err(ClientTokenError::FormatoInvalido { .. })
                ),
                "header vazio deveria rejeitar: {raw:?}"
            );
        }
    }

    #[test]
    fn solve_e_verify_conferem_por_hash_recomputado() {
        for (header, bits) in [("fixture-a", 0u32), ("fixture-b", 4), ("fixture-c", 12)] {
            let challenge = Challenge {
                header: header.into(),
                bits,
            };
            let solved = solve(&challenge, 1_000_000).unwrap();
            assert_eq!(solved.header, header);
            assert_eq!(solved.bits, bits);
            assert_eq!(solved.resposta(), format!("{header}:{}", solved.nonce));
            // Confere re-hasheando, sem confiar no solver:
            assert!(verify(&challenge, solved.nonce), "{header} bits={bits}");
            assert!(solved.is_valid());
            assert!(
                zeros_independentes(header, solved.nonce) >= bits,
                "hash recomputado deve ter >={bits} zeros à esquerda"
            );
            // A busca começa em 0: o nonce anterior (se houver) não serve.
            if solved.nonce > 0 {
                assert!(
                    zeros_independentes(header, solved.nonce - 1) < bits,
                    "nonce-1 também serviria: a busca não é a partir de 0"
                );
            }
        }
    }

    #[test]
    fn solve_cruza_fronteira_do_primeiro_byte_bits_9() {
        // bits=9 exige o primeiro byte zerado (8 bits) **e** o bit mais
        // significativo do segundo byte zerado — só "bytes zerados" não
        // basta para conferir.
        let challenge = Challenge::parse("hashcash:9:fronteira-9").unwrap();
        let solved = solve(&challenge, 1_000_000).unwrap();
        let digest = Sha1::digest(solved.resposta().as_bytes());
        assert_eq!(digest[0], 0, "os 8 primeiros bits são o primeiro byte");
        assert!(digest[1] < 0x80, "o 9º bit (MSB do 2º byte) também é zero");
        assert!(zeros_independentes("fronteira-9", solved.nonce) >= 9);
        assert!(verify(&challenge, solved.nonce));
    }

    #[test]
    fn solve_bits_16_confere_rehasheando() {
        let challenge = Challenge::parse("hashcash:16:fronteira-16").unwrap();
        let solved = solve(&challenge, 2_000_000).unwrap();
        assert!(zeros_independentes("fronteira-16", solved.nonce) >= 16);
        assert!(verify(&challenge, solved.nonce));
    }

    #[test]
    fn verify_reprova_nonce_errado() {
        let challenge = Challenge::parse("hashcash:12:fixture-nonce").unwrap();
        let solved = solve(&challenge, 1_000_000).unwrap();
        let errado = nonce_invalido("fixture-nonce", 12, solved.nonce + 1);
        assert!(!verify(&challenge, errado));
        assert!(
            !SolvedChallenge {
                header: "fixture-nonce".into(),
                nonce: errado,
                bits: 12,
            }
            .is_valid()
        );
    }

    #[test]
    fn solve_estoura_tentativas_sem_loop_infinito() {
        // Dificuldade praticamente impossível no orçamento dado.
        let challenge = Challenge::parse("hashcash:40:impossivel").unwrap();
        assert_eq!(
            solve(&challenge, 10),
            Err(ClientTokenError::Exhausted { attempts: 10 })
        );
        // max_attempts = 0: erro imediato, mesmo com bits=0 (que o
        // nonce 0 resolveria).
        let facil = Challenge::parse("hashcash:0:facil").unwrap();
        assert_eq!(
            solve(&facil, 0),
            Err(ClientTokenError::Exhausted { attempts: 0 })
        );
    }

    #[test]
    fn classify_reconhece_os_nomes_do_elf_e_aliases() {
        assert_eq!(classify("HashCash"), ChallengeKind::HashCash);
        assert_eq!(classify("HASHCASH"), ChallengeKind::HashCash);
        assert_eq!(classify("hashcash"), ChallengeKind::HashCash);
        assert_eq!(classify("ClientSecretHMAC"), ChallengeKind::Hmac);
        assert_eq!(classify("HMAC"), ChallengeKind::Hmac);
        assert_eq!(classify("EvaluateJS"), ChallengeKind::EvaluateJs);
        assert_eq!(classify("EVALUATE_JS"), ChallengeKind::EvaluateJs);
        assert_eq!(classify("evaluate-js"), ChallengeKind::EvaluateJs);
        assert_eq!(classify("outro-tipo"), ChallengeKind::Unknown);
        assert_eq!(classify(""), ChallengeKind::Unknown);
    }

    #[test]
    fn solve_any_so_resolve_hashcash_o_resto_e_unsupported_explicito() {
        for kind in [
            ChallengeKind::Hmac,
            ChallengeKind::EvaluateJs,
            ChallengeKind::Unknown,
        ] {
            assert_eq!(
                solve_any(kind, "hashcash:4:fixture", 1000),
                Err(ClientTokenError::UnsupportedChallenge { kind })
            );
        }
        let solved =
            solve_any(ChallengeKind::HashCash, "hashcash:9:fixture-any", 1_000_000).unwrap();
        assert!(solved.is_valid());
        // HashCash com formato ruim propaga o erro de parse.
        assert!(matches!(
            solve_any(ChallengeKind::HashCash, "errado:9:x", 10),
            Err(ClientTokenError::FormatoInvalido { .. })
        ));
    }

    #[test]
    fn grant_caminho_feliz_avanca_para_granted_e_respeita_ttl() {
        let challenge = Challenge::parse("hashcash:12:fixture-grant").unwrap();
        let solved = solve(&challenge, 1_000_000).unwrap();
        let (token, stage) = grant(AuthStage::ClientTokenChallenge, &solved, 1_000, 60).unwrap();
        assert_eq!(stage, AuthStage::ClientTokenGranted);
        assert_eq!(token.solved, solved);
        assert_eq!(token.granted_at, 1_000);
        assert_eq!(token.ttl_secs, 60);
        assert!(!token.is_expired(1_000));
        assert!(!token.is_expired(1_059));
        assert!(token.is_expired(1_060));
        assert!(token.is_expired(9_999_999));
        // ttl=0 expira já na emissão.
        let (token0, _) = grant(AuthStage::ClientTokenChallenge, &solved, 500, 0).unwrap();
        assert!(token0.is_expired(500));
    }

    #[test]
    fn grant_recusa_estagio_errado_e_nonce_invalido() {
        let challenge = Challenge::parse("hashcash:12:fixture-grant").unwrap();
        let solved = solve(&challenge, 1_000_000).unwrap();
        for stage in [
            AuthStage::Initial,
            AuthStage::ClientTokenGranted,
            AuthStage::Login5Submit,
            AuthStage::Authenticated,
        ] {
            assert_eq!(
                grant(stage, &solved, 1_000, 60),
                Err(ClientTokenError::EstagioInvalido {
                    esperado: AuthStage::ClientTokenChallenge,
                    atual: stage,
                }),
                "estágio {stage:?} não deveria conceder"
            );
        }
        let errado = nonce_invalido("fixture-grant", 12, solved.nonce + 1);
        let invalido = SolvedChallenge {
            header: "fixture-grant".into(),
            nonce: errado,
            bits: 12,
        };
        assert_eq!(
            grant(AuthStage::ClientTokenChallenge, &invalido, 1_000, 60),
            Err(ClientTokenError::NonceInvalido)
        );
    }

    #[test]
    fn expired_back_so_volta_de_granted_com_token_expirado() {
        let challenge = Challenge::parse("hashcash:9:fixture-expira").unwrap();
        let solved = solve(&challenge, 1_000_000).unwrap();
        let (token, _) = grant(AuthStage::ClientTokenChallenge, &solved, 1_000, 60).unwrap();
        // Expirado + Granted -> volta a ClientTokenChallenge.
        assert_eq!(
            expired_back(AuthStage::ClientTokenGranted, &token, 1_060),
            Some(AuthStage::ClientTokenChallenge)
        );
        // Não expirado -> estágio inalterado.
        assert_eq!(
            expired_back(AuthStage::ClientTokenGranted, &token, 1_059),
            None
        );
        // Expirado mas fora de Granted -> nada muda.
        assert_eq!(
            expired_back(AuthStage::ClientTokenChallenge, &token, 1_060),
            None
        );
        assert_eq!(expired_back(AuthStage::Login5Submit, &token, 1_060), None);
    }

    #[test]
    fn mensagens_de_erro_sao_em_pt_br_todas() {
        // As mensagens são a interface com o usuário final; trava que
        // nenhuma variante ficou com texto vazio/placeholder.
        let erros = [
            ClientTokenError::FormatoInvalido {
                detalhe: "detalhe de teste".into(),
            },
            ClientTokenError::Exhausted { attempts: 7 },
            ClientTokenError::UnsupportedChallenge {
                kind: ChallengeKind::Hmac,
            },
            ClientTokenError::NonceInvalido,
            ClientTokenError::EstagioInvalido {
                esperado: AuthStage::ClientTokenChallenge,
                atual: AuthStage::Initial,
            },
        ];
        for erro in &erros {
            let msg = erro.to_string();
            assert!(msg.len() > 10, "mensagem curta demais: {msg:?}");
        }
    }
}
