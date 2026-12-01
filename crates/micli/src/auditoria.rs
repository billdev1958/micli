//! `micli audit`: wiring de la auditoría determinista de un rango de
//! commits. Los chequeos viven en `micli-audit`; aquí se leen los manifests
//! y el trace de cada commit, se corren los gates y se arma el informe.

use crate::comandos::{estados_desde_trace, gates_en_sandbox};
use crate::rutas;
use anyhow::{Context, bail};
use micli_agent::{EjecutorGates, GateSpec, GatesEnHost};
use micli_audit::{
    GitCli, Hallazgo, Rango, Regla, ReglasRutas, Repo, SpecSellada, auditar_rutas, specs_alteradas,
    trace_extiende,
};
use micli_core::State;
use micli_manifest::{AgentRules, RequirementsFile};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// Líneas finales de la salida de un gate fallido que se muestran.
const COLA_GATE: usize = 15;

/// Resultado de `micli audit`: el informe y si el rango quedó sin hallazgos.
pub struct Auditoria {
    pub texto: String,
    pub limpia: bool,
}

/// Un gate corrido sobre el head.
struct GateCorrido {
    nombre: String,
    requerido: bool,
    paso: bool,
    exit_code: Option<i32>,
    salida: String,
}

/// Ruta de un archivo de `.micli/` relativa al proyecto, con `/` (como la
/// usa git en cualquier plataforma).
fn en_micli(archivo: &str) -> String {
    format!("{}/{archivo}", rutas::DIR_PROYECTO)
}

/// `micli audit <base>..<head>`.
pub fn audit(
    proyecto: &Path,
    rango: &str,
    usar_sandbox: bool,
    sin_gates: bool,
) -> anyhow::Result<Auditoria> {
    let git = GitCli::nuevo(proyecto);
    let rango = git.resolver_rango(rango)?;
    let (reglas, mut hallazgos) = auditar_estatico(&git, &rango)?;

    let gates = if sin_gates {
        None
    } else {
        let corridos = correr_gates(&git, &rango, &reglas, usar_sandbox)?;
        for gate in corridos.iter().filter(|g| g.requerido && !g.paso) {
            hallazgos.push(Hallazgo {
                regla: Regla::GateFallido,
                ruta: None,
                detalle: format!(
                    "el gate requerido `{}` no pasó sobre el head (código de salida {})",
                    gate.nombre,
                    gate.exit_code
                        .map_or_else(|| "desconocido".to_owned(), |c| c.to_string())
                ),
            });
        }
        Some(corridos)
    };

    Ok(Auditoria {
        texto: informe(&rango, &hallazgos, gates.as_deref()),
        limpia: hallazgos.is_empty(),
    })
}

/// Los chequeos que no ejecutan nada: solo comparan lo que git guarda en la
/// base, el merge-base y el head. Devuelve también las reglas de la base,
/// que son las que deciden qué gates correr.
fn auditar_estatico(repo: &dyn Repo, rango: &Rango) -> anyhow::Result<(AgentRules, Vec<Hallazgo>)> {
    let ruta_reglas = en_micli(rutas::ARCHIVO_REGLAS);
    let ruta_trace = en_micli(rutas::ARCHIVO_TRACE);
    let ruta_reqs = en_micli(rutas::ARCHIVO_REQUIREMENTS);

    // Las reglas salen de la base: el rango no elige con qué se le mide.
    let Some(texto_reglas) = repo.leer(&rango.base, &ruta_reglas)? else {
        bail!(
            "el commit base {} no tiene {ruta_reglas}: no hay reglas con las que auditar",
            corto(&rango.base)
        );
    };
    let reglas = AgentRules::parse(&texto_reglas)
        .with_context(|| format!("{ruta_reglas} del commit base es inválido"))?;

    let mut hallazgos = auditar_rutas(
        repo,
        rango,
        &ReglasRutas {
            protegidas: reglas.protected.paths.clone(),
            dependencias: reglas.protected.dependency_files.clone(),
            inmutables: reglas.audit.immutable.clone(),
            // El trace y las specs tienen chequeos propios y más estrictos
            // que "no tocar": agregar eventos y declarar requerimientos
            // nuevos es el uso normal de micli.
            exentas: vec![ruta_trace.clone(), ruta_reqs.clone()],
        },
    )?;

    let trace_previo = repo.leer(&rango.merge_base, &ruta_trace)?;
    let trace_head = repo.leer(&rango.head, &ruta_trace)?;
    hallazgos.extend(trace_extiende(
        trace_previo.as_deref(),
        trace_head.as_deref(),
        &ruta_trace,
    ));
    if let Some(contenido) = &trace_head
        && let Err(error) = micli_trace::verificar_contenido(contenido)
    {
        hallazgos.push(Hallazgo {
            regla: Regla::TraceRoto,
            ruta: Some(ruta_trace.clone()),
            detalle: format!("la cadena del trace del head no verifica: {error}"),
        });
    }

    let aprobadas = specs_aprobadas(repo, rango, trace_previo.as_deref(), &ruta_reqs)?;
    if !aprobadas.is_empty() {
        match repo.leer(&rango.head, &ruta_reqs)? {
            None => hallazgos.extend(specs_alteradas(&aprobadas, &[], &ruta_reqs)),
            Some(texto) => match RequirementsFile::parse(&texto) {
                Ok(archivo) => {
                    hallazgos.extend(specs_alteradas(&aprobadas, &selladas(&archivo), &ruta_reqs));
                }
                Err(error) => hallazgos.push(Hallazgo {
                    regla: Regla::SpecAlterada,
                    ruta: Some(ruta_reqs.clone()),
                    detalle: format!(
                        "el archivo del head es inválido y no se pueden comparar las specs \
                         aprobadas: {error}"
                    ),
                }),
            },
        }
    }

    Ok((reglas, hallazgos))
}

fn selladas(archivo: &RequirementsFile) -> Vec<SpecSellada> {
    archivo
        .requirements
        .iter()
        .map(|r| SpecSellada {
            id: r.id.as_str().to_owned(),
            titulo: r.titulo.clone(),
            spec: r.spec.clone(),
        })
        .collect()
}

/// Los requerimientos cuya spec ya estaba aprobada antes del rango: los que
/// en el trace del merge-base pasaron de `Draft`, con el texto que tenían
/// ahí. Sin trace o sin `requirements.toml` previos no hay nada sellado.
fn specs_aprobadas(
    repo: &dyn Repo,
    rango: &Rango,
    trace_previo: Option<&str>,
    ruta_reqs: &str,
) -> anyhow::Result<Vec<SpecSellada>> {
    let Some(trace_previo) = trace_previo else {
        return Ok(Vec::new());
    };
    let Some(texto_reqs) = repo.leer(&rango.merge_base, ruta_reqs)? else {
        return Ok(Vec::new());
    };
    // Si el punto de partida ya era ilegible no es culpa del rango: no hay
    // contra qué comparar. La integridad del head se revisa por separado.
    let (Ok(entradas), Ok(archivo)) = (
        micli_trace::parsear(trace_previo),
        RequirementsFile::parse(&texto_reqs),
    ) else {
        return Ok(Vec::new());
    };
    let (estados, _) = estados_desde_trace(&entradas);
    Ok(selladas(&archivo)
        .into_iter()
        .filter(|s| estados.get(&s.id).is_some_and(|e| *e != State::Draft))
        .collect())
}

/// Corre los gates de la base sobre una copia limpia del head (un worktree
/// temporal), para que el resultado no dependa del árbol de trabajo local.
fn correr_gates(
    git: &GitCli,
    rango: &Rango,
    reglas: &AgentRules,
    usar_sandbox: bool,
) -> anyhow::Result<Vec<GateCorrido>> {
    if reglas.gates.is_empty() {
        return Ok(Vec::new());
    }
    let copia = std::env::temp_dir().join(format!(
        "micli-audit-{}-{}",
        std::process::id(),
        corto(&rango.head)
    ));
    git.crear_worktree(&rango.head, &copia)
        .context("no se pudo crear la copia limpia del head")?;
    let resultado = correr_gates_en(git, &copia, reglas, usar_sandbox);
    // La copia se quita siempre, también si un gate no se pudo ejecutar.
    let limpieza = git.quitar_worktree(&copia);
    let corridos = resultado?;
    limpieza.context("no se pudo quitar la copia temporal del head")?;
    Ok(corridos)
}

fn correr_gates_en(
    git: &GitCli,
    copia: &Path,
    reglas: &AgentRules,
    usar_sandbox: bool,
) -> anyhow::Result<Vec<GateCorrido>> {
    // Si el proyecto vive en un subdirectorio del repositorio, los gates
    // corren en ese mismo subdirectorio de la copia.
    let dir: PathBuf = copia.join(git.prefijo()?);
    let mut en_sandbox;
    let mut en_host = GatesEnHost;
    let ejecutor: &mut dyn EjecutorGates = if usar_sandbox {
        en_sandbox = gates_en_sandbox(reglas, &dir, true)?;
        &mut en_sandbox
    } else {
        &mut en_host
    };

    let mut corridos = Vec::new();
    for gate in &reglas.gates {
        let resultado = ejecutor.ejecutar(
            &GateSpec {
                name: gate.name.clone(),
                cmd: gate.cmd.clone(),
                required: gate.required,
            },
            &dir,
        )?;
        corridos.push(GateCorrido {
            nombre: gate.name.clone(),
            requerido: gate.required,
            paso: resultado.paso,
            exit_code: resultado.exit_code,
            salida: resultado.salida,
        });
    }
    Ok(corridos)
}

/// Los primeros 12 caracteres de un SHA, para mostrar.
fn corto(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

fn informe(rango: &Rango, hallazgos: &[Hallazgo], gates: Option<&[GateCorrido]>) -> String {
    let mut s = format!(
        "Auditoría de {}..{}\n  cambios medidos desde el ancestro común {}\n  reglas tomadas del commit base {}\n",
        corto(&rango.base),
        corto(&rango.head),
        corto(&rango.merge_base),
        corto(&rango.base),
    );

    match gates {
        None => s.push_str("\nGates: omitidos (--sin-gates)\n"),
        Some([]) => s.push_str("\nGates: la base no declara ninguno\n"),
        Some(corridos) => {
            let _ = writeln!(s, "\nGates sobre {}:", corto(&rango.head));
            for gate in corridos {
                let estado = if gate.paso {
                    "OK".to_owned()
                } else {
                    format!(
                        "FALLÓ (código de salida {})",
                        gate.exit_code
                            .map_or_else(|| "desconocido".to_owned(), |c| c.to_string())
                    )
                };
                let tipo = if gate.requerido { "" } else { " [advisory]" };
                let _ = writeln!(s, "  {:<12} {estado}{tipo}", gate.nombre);
                if !gate.paso {
                    for linea in cola(&gate.salida, COLA_GATE) {
                        let _ = writeln!(s, "      | {linea}");
                    }
                }
            }
        }
    }

    if hallazgos.is_empty() {
        s.push_str("\nRESULTADO: LIMPIA, sin hallazgos");
        if gates.is_none() {
            s.push_str(" en los chequeos del diff (los gates no se corrieron)");
        }
        s.push('.');
        return s;
    }

    let _ = writeln!(s, "\nHallazgos ({}):", hallazgos.len());
    for h in hallazgos {
        match &h.ruta {
            Some(ruta) => {
                let _ = writeln!(s, "  [{}] {ruta}: {}", h.regla, h.detalle);
            }
            None => {
                let _ = writeln!(s, "  [{}] {}", h.regla, h.detalle);
            }
        }
    }
    let _ = write!(
        s,
        "\nRESULTADO: {} hallazgo(s). Una persona debe revisarlos antes de integrar este rango.",
        hallazgos.len()
    );
    s
}

/// Últimas `n` líneas no vacías de un texto.
fn cola(texto: &str, n: usize) -> Vec<&str> {
    let lineas: Vec<&str> = texto.lines().filter(|l| !l.trim().is_empty()).collect();
    let desde = lineas.len().saturating_sub(n);
    lineas[desde..].to_vec()
}
