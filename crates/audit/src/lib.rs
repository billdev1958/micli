//! Auditoría determinista de un rango de commits (`micli audit`).
//!
//! `micli run` solo vigila lo que ocurre dentro de su propio ciclo. Este
//! crate revisa commits que llegaron por cualquier otro camino (una rama de
//! otra persona, un pull request) contra las reglas del proyecto, sin LLM:
//! cada chequeo es código Rust sobre lo que git reporta.
//!
//! Dos decisiones lo sostienen:
//!
//! - Las reglas se leen del commit **base**, nunca del head: un rango no
//!   puede aflojar `agent_rules.toml` y auditarse con sus propias reglas.
//! - Lo que el rango cambió se mide desde el **merge-base**, para no culpar
//!   al head de lo que la base avanzó por su cuenta.
//!
//! El crate no conoce los manifests ni el trace (no depende de esos crates):
//! recibe datos planos y devuelve [`Hallazgo`]s; el wiring lo hace el binario.

mod chequeos;
mod git;

pub use chequeos::{
    Hallazgo, Regla, ReglasRutas, SpecSellada, auditar_rutas, specs_alteradas, trace_extiende,
};
pub use git::{Cambio, GitCli, Rango, Repo, TipoCambio};

/// Errores de la auditoría.
#[derive(Debug, thiserror::Error)]
pub enum AuditError {
    #[error("no se pudo ejecutar git: {0}. ¿Está instalado y en el PATH?")]
    GitNoEjecutable(#[source] std::io::Error),
    #[error("`git {args}` falló (código de salida {}): {stderr}",
        exit_code.map_or_else(|| "desconocido".to_owned(), |c| c.to_string()))]
    Git {
        args: String,
        exit_code: Option<i32>,
        stderr: String,
    },
    #[error("rango inválido `{0}`: se espera `<base>..<head>`")]
    RangoInvalido(String),
    #[error("salida de git ilegible: {0}")]
    SalidaIlegible(String),
}
