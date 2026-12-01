//! Los chequeos: funciones que reciben datos planos y devuelven hallazgos.
//! Ninguna decide con criterio: cada una compara lo que hay contra una regla
//! declarada.

use crate::AuditError;
use crate::git::{Rango, Repo};

/// La regla que un hallazgo viola.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Regla {
    /// Se tocó una ruta de `[protected] paths`.
    RutaProtegida,
    /// Se tocó un archivo de `[protected] dependency_files`.
    ArchivoDependencias,
    /// Se modificó o borró un archivo de `[audit] immutable`.
    RutaInmutable,
    /// El trace del head no es el de la base con eventos agregados al final.
    TraceReescrito,
    /// La cadena de hashes del trace del head no verifica.
    TraceRoto,
    /// Cambió la spec de un requerimiento que ya había sido aprobado.
    SpecAlterada,
    /// Un gate requerido no pasó sobre el head.
    GateFallido,
}

impl Regla {
    /// Identificador estable, para la salida y para buscar en logs de CI.
    pub fn codigo(self) -> &'static str {
        match self {
            Self::RutaProtegida => "ruta-protegida",
            Self::ArchivoDependencias => "dependencias",
            Self::RutaInmutable => "ruta-inmutable",
            Self::TraceReescrito => "trace-reescrito",
            Self::TraceRoto => "trace-roto",
            Self::SpecAlterada => "spec-alterada",
            Self::GateFallido => "gate-fallido",
        }
    }
}

impl std::fmt::Display for Regla {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.codigo())
    }
}

/// Algo que el rango hizo y que una regla del proyecto no permite sin que
/// una persona lo revise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hallazgo {
    pub regla: Regla,
    /// Archivo involucrado, si el hallazgo es sobre uno.
    pub ruta: Option<String>,
    pub detalle: String,
}

/// Las reglas sobre rutas, ya extraídas del `agent_rules.toml` de la base.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReglasRutas {
    /// Globs de `[protected] paths`.
    pub protegidas: Vec<String>,
    /// Globs de `[protected] dependency_files`.
    pub dependencias: Vec<String>,
    /// Globs de `[audit] immutable`.
    pub inmutables: Vec<String>,
    /// Rutas exactas que el chequeo de rutas protegidas no reporta porque
    /// tienen un chequeo propio y más estricto (el trace y las specs).
    pub exentas: Vec<String>,
}

/// Revisa qué rutas reguladas tocó el rango (desde su merge-base).
pub fn auditar_rutas(
    repo: &dyn Repo,
    rango: &Rango,
    reglas: &ReglasRutas,
) -> Result<Vec<Hallazgo>, AuditError> {
    let desde = rango.merge_base.as_str();
    let hasta = rango.head.as_str();
    let mut hallazgos = Vec::new();

    for cambio in repo.cambios(desde, hasta, &reglas.protegidas)? {
        if reglas.exentas.contains(&cambio.ruta) {
            continue;
        }
        hallazgos.push(Hallazgo {
            regla: Regla::RutaProtegida,
            detalle: format!("ruta protegida: archivo {}", cambio.tipo),
            ruta: Some(cambio.ruta),
        });
    }
    for cambio in repo.cambios(desde, hasta, &reglas.dependencias)? {
        hallazgos.push(Hallazgo {
            regla: Regla::ArchivoDependencias,
            detalle: format!(
                "archivo de dependencias {}: requiere aprobación humana",
                cambio.tipo
            ),
            ruta: Some(cambio.ruta),
        });
    }
    for cambio in repo.cambios(desde, hasta, &reglas.inmutables)? {
        // Agregar archivos nuevos es justo lo que una ruta inmutable permite.
        if !cambio.tipo.altera_lo_existente() {
            continue;
        }
        hallazgos.push(Hallazgo {
            regla: Regla::RutaInmutable,
            detalle: format!(
                "ruta inmutable: archivo {}; aquí solo se agregan archivos nuevos",
                cambio.tipo
            ),
            ruta: Some(cambio.ruta),
        });
    }
    Ok(hallazgos)
}

fn lineas(texto: &str) -> impl Iterator<Item = &str> {
    texto.lines().filter(|l| !l.trim().is_empty())
}

/// Comprueba que el trace del head sea el de la base con eventos agregados
/// al final: ninguna línea previa cambió, se movió ni desapareció. `None` en
/// un lado significa que el archivo no existe en ese commit.
pub fn trace_extiende(base: Option<&str>, head: Option<&str>, ruta: &str) -> Option<Hallazgo> {
    let base = base?;
    let hallazgo = |detalle: String| {
        Some(Hallazgo {
            regla: Regla::TraceReescrito,
            ruta: Some(ruta.to_owned()),
            detalle,
        })
    };
    let Some(head) = head else {
        return hallazgo("el trace fue eliminado".to_owned());
    };
    let mut del_head = lineas(head);
    for (indice, linea_base) in lineas(base).enumerate() {
        match del_head.next() {
            Some(linea_head) if linea_head == linea_base => {}
            Some(_) => {
                return hallazgo(format!(
                    "el evento {indice} del trace fue alterado; el trace es append-only"
                ));
            }
            None => {
                return hallazgo(format!(
                    "el trace fue truncado: falta desde el evento {indice}"
                ));
            }
        }
    }
    None
}

/// Lo que quedó comprometido al aprobar la spec de un requerimiento.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecSellada {
    pub id: String,
    pub titulo: String,
    pub spec: String,
}

/// Compara los requerimientos ya aprobados en la base (`aprobadas`) contra
/// todos los declarados en el head. Un requerimiento aprobado no puede
/// desaparecer ni cambiar de título o de spec; agregar requerimientos nuevos
/// es libre.
pub fn specs_alteradas(
    aprobadas: &[SpecSellada],
    head: &[SpecSellada],
    ruta: &str,
) -> Vec<Hallazgo> {
    let mut hallazgos = Vec::new();
    for sellada in aprobadas {
        let detalle = match head.iter().find(|r| r.id == sellada.id) {
            None => Some("fue eliminado después de aprobarse su spec"),
            Some(actual) if actual.spec != sellada.spec => {
                Some("su spec cambió después de aprobarse")
            }
            Some(actual) if actual.titulo != sellada.titulo => {
                Some("su título cambió después de aprobarse la spec")
            }
            Some(_) => None,
        };
        if let Some(detalle) = detalle {
            hallazgos.push(Hallazgo {
                regla: Regla::SpecAlterada,
                ruta: Some(ruta.to_owned()),
                detalle: format!("requerimiento `{}`: {detalle}", sellada.id),
            });
        }
    }
    hallazgos
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::{Cambio, TipoCambio};
    use proptest::prelude::*;
    use std::collections::HashMap;

    const TRACE: &str = ".micli/trace.jsonl";
    const REQS: &str = ".micli/requirements.toml";

    /// Repositorio de mentira: responde por patrón, sin interpretar globs.
    /// La interpretación real de los globs se prueba contra git en
    /// `tests/git.rs`.
    #[derive(Default)]
    struct RepoFalso {
        por_patron: HashMap<String, Vec<Cambio>>,
    }

    impl RepoFalso {
        fn con(mut self, patron: &str, ruta: &str, tipo: TipoCambio) -> Self {
            self.por_patron
                .entry(patron.to_owned())
                .or_default()
                .push(Cambio {
                    ruta: ruta.to_owned(),
                    tipo,
                });
            self
        }
    }

    impl Repo for RepoFalso {
        fn cambios(
            &self,
            _desde: &str,
            _hasta: &str,
            patrones: &[String],
        ) -> Result<Vec<Cambio>, AuditError> {
            Ok(patrones
                .iter()
                .filter_map(|p| self.por_patron.get(p))
                .flatten()
                .cloned()
                .collect())
        }

        fn leer(&self, _rev: &str, _ruta: &str) -> Result<Option<String>, AuditError> {
            Ok(None)
        }
    }

    fn rango() -> Rango {
        Rango {
            base: "b".repeat(40),
            head: "h".repeat(40),
            merge_base: "m".repeat(40),
        }
    }

    fn globs(patrones: &[&str]) -> Vec<String> {
        patrones.iter().map(|p| (*p).to_owned()).collect()
    }

    #[test]
    fn reporta_rutas_protegidas_y_dependencias_tocadas() {
        let repo = RepoFalso::default()
            .con(
                "scripts/gate/**",
                "scripts/gate/test.sh",
                TipoCambio::Modificado,
            )
            .con("go.mod", "go.mod", TipoCambio::Modificado);
        let reglas = ReglasRutas {
            protegidas: globs(&["scripts/gate/**"]),
            dependencias: globs(&["go.mod"]),
            ..ReglasRutas::default()
        };
        let hallazgos = auditar_rutas(&repo, &rango(), &reglas).unwrap();
        assert_eq!(hallazgos.len(), 2);
        assert_eq!(hallazgos[0].regla, Regla::RutaProtegida);
        assert_eq!(hallazgos[0].ruta.as_deref(), Some("scripts/gate/test.sh"));
        assert_eq!(hallazgos[1].regla, Regla::ArchivoDependencias);
        assert_eq!(hallazgos[1].ruta.as_deref(), Some("go.mod"));
    }

    #[test]
    fn las_rutas_exentas_no_cuentan_como_protegidas() {
        let repo = RepoFalso::default()
            .con(".micli/**", TRACE, TipoCambio::Modificado)
            .con(
                ".micli/**",
                ".micli/agent_rules.toml",
                TipoCambio::Modificado,
            );
        let reglas = ReglasRutas {
            protegidas: globs(&[".micli/**"]),
            exentas: globs(&[TRACE, REQS]),
            ..ReglasRutas::default()
        };
        let hallazgos = auditar_rutas(&repo, &rango(), &reglas).unwrap();
        assert_eq!(hallazgos.len(), 1);
        assert_eq!(
            hallazgos[0].ruta.as_deref(),
            Some(".micli/agent_rules.toml")
        );
    }

    #[test]
    fn una_ruta_inmutable_admite_archivos_nuevos_pero_no_ediciones_ni_borrados() {
        let repo = RepoFalso::default()
            .con(
                "migrations/*.sql",
                "migrations/00001_a.sql",
                TipoCambio::Modificado,
            )
            .con(
                "migrations/*.sql",
                "migrations/00002_b.sql",
                TipoCambio::Agregado,
            )
            .con(
                "migrations/*.sql",
                "migrations/00000_z.sql",
                TipoCambio::Borrado,
            );
        let reglas = ReglasRutas {
            inmutables: globs(&["migrations/*.sql"]),
            ..ReglasRutas::default()
        };
        let hallazgos = auditar_rutas(&repo, &rango(), &reglas).unwrap();
        let rutas: Vec<_> = hallazgos.iter().filter_map(|h| h.ruta.as_deref()).collect();
        assert_eq!(
            rutas,
            vec!["migrations/00001_a.sql", "migrations/00000_z.sql"]
        );
        assert!(hallazgos.iter().all(|h| h.regla == Regla::RutaInmutable));
    }

    #[test]
    fn sin_reglas_no_hay_hallazgos() {
        let repo = RepoFalso::default().con("x", "x", TipoCambio::Modificado);
        let hallazgos = auditar_rutas(&repo, &rango(), &ReglasRutas::default()).unwrap();
        assert!(hallazgos.is_empty());
    }

    #[test]
    fn el_trace_puede_crecer_pero_no_cambiar_truncarse_ni_desaparecer() {
        let base = "uno\ndos\n";
        assert!(trace_extiende(Some(base), Some("uno\ndos\ntres\n"), TRACE).is_none());
        assert!(trace_extiende(Some(base), Some(base), TRACE).is_none());
        // Sin trace en la base no hay nada que proteger.
        assert!(trace_extiende(None, Some("uno\n"), TRACE).is_none());
        assert!(trace_extiende(None, None, TRACE).is_none());

        let alterado = trace_extiende(Some(base), Some("uno\nDOS\ntres\n"), TRACE).unwrap();
        assert_eq!(alterado.regla, Regla::TraceReescrito);
        assert!(
            alterado.detalle.contains("evento 1"),
            "{}",
            alterado.detalle
        );

        let truncado = trace_extiende(Some(base), Some("uno\n"), TRACE).unwrap();
        assert!(
            truncado.detalle.contains("truncado"),
            "{}",
            truncado.detalle
        );

        let borrado = trace_extiende(Some(base), None, TRACE).unwrap();
        assert!(borrado.detalle.contains("eliminado"), "{}", borrado.detalle);
    }

    fn sellada(id: &str, titulo: &str, spec: &str) -> SpecSellada {
        SpecSellada {
            id: id.to_owned(),
            titulo: titulo.to_owned(),
            spec: spec.to_owned(),
        }
    }

    #[test]
    fn una_spec_aprobada_no_puede_cambiar_ni_desaparecer() {
        let aprobadas = vec![
            sellada("R-1", "Alta", "crear usuario"),
            sellada("R-2", "Baja", "borrar usuario"),
            sellada("R-3", "Login", "entrar"),
            sellada("R-4", "Salir", "cerrar sesión"),
        ];
        let head = vec![
            sellada("R-1", "Alta", "crear usuario"),
            sellada("R-2", "Baja", "borrar usuario y sus datos"),
            sellada("R-3", "Acceso", "entrar"),
            sellada("R-9", "Nuevo", "algo nuevo"),
        ];
        let hallazgos = specs_alteradas(&aprobadas, &head, REQS);
        let detalles: Vec<_> = hallazgos.iter().map(|h| h.detalle.as_str()).collect();
        assert_eq!(hallazgos.len(), 3, "{detalles:?}");
        assert!(detalles[0].contains("`R-2`") && detalles[0].contains("spec cambió"));
        assert!(detalles[1].contains("`R-3`") && detalles[1].contains("título cambió"));
        assert!(detalles[2].contains("`R-4`") && detalles[2].contains("eliminado"));
        assert!(hallazgos.iter().all(|h| h.regla == Regla::SpecAlterada));
    }

    fn linea() -> impl Strategy<Value = String> {
        "[a-z0-9{}:\",]{1,24}"
    }

    proptest! {
        /// Agregar eventos al final nunca es un hallazgo.
        #[test]
        fn agregar_al_final_siempre_extiende(
            base in proptest::collection::vec(linea(), 0..12),
            extra in proptest::collection::vec(linea(), 0..12),
        ) {
            let texto_base: String = base.iter().map(|l| format!("{l}\n")).collect();
            let texto_head: String =
                base.iter().chain(&extra).map(|l| format!("{l}\n")).collect();
            prop_assert!(trace_extiende(Some(&texto_base), Some(&texto_head), TRACE).is_none());
        }

        /// Alterar cualquier evento previo siempre se detecta, se agregue lo
        /// que se agregue después.
        #[test]
        fn alterar_un_evento_previo_siempre_se_detecta(
            base in proptest::collection::vec(linea(), 1..12),
            extra in proptest::collection::vec(linea(), 0..12),
            posicion in any::<proptest::sample::Index>(),
        ) {
            let texto_base: String = base.iter().map(|l| format!("{l}\n")).collect();
            let mut alterada = base.clone();
            let i = posicion.index(alterada.len());
            alterada[i].push('!');
            let texto_head: String =
                alterada.iter().chain(&extra).map(|l| format!("{l}\n")).collect();
            prop_assert!(trace_extiende(Some(&texto_base), Some(&texto_head), TRACE).is_some());
        }

        /// Declarar requerimientos nuevos nunca altera los ya aprobados.
        #[test]
        fn agregar_requerimientos_nunca_es_hallazgo(
            aprobados in proptest::collection::vec(("[a-z]{1,8}", "[a-z ]{0,16}"), 0..8),
            nuevos in proptest::collection::vec(("[A-Z]{1,8}", "[a-z ]{0,16}"), 0..8),
        ) {
            let aprobadas: Vec<SpecSellada> = aprobados
                .iter()
                .enumerate()
                .map(|(i, (titulo, spec))| sellada(&format!("ok-{i}"), titulo, spec))
                .collect();
            let mut head = aprobadas.clone();
            head.extend(
                nuevos
                    .iter()
                    .enumerate()
                    .map(|(i, (titulo, spec))| sellada(&format!("nuevo-{i}"), titulo, spec)),
            );
            prop_assert!(specs_alteradas(&aprobadas, &head, REQS).is_empty());
        }
    }
}
