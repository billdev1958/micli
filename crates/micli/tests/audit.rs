//! Tests de extremo a extremo de `micli audit`: el binario real contra
//! repositorios git reales en directorios temporales.
#![allow(clippy::unwrap_used)]

use micli_core::{Event, RequirementId, State};
use micli_trace::{Payload, Trace};
use std::path::Path;
use std::process::{Command, Output};

const REGLAS: &str = r#"version = 1

[project]
name = "demo"
profile = "go"

[[gates]]
name = "tests"
cmd = "test -f aprobado.txt"
required = true

[[gates]]
name = "estilo"
cmd = "test -f estilo.txt"
required = false

[protected]
paths = ["scripts/gate/**", ".micli/**"]
dependency_files = ["go.mod"]

[audit]
immutable = ["migrations/*.sql"]
"#;

const REQUERIMIENTOS: &str = r#"version = 1

[[requirements]]
id = "REQ-1"
titulo = "Alta de usuarios"
spec = "Dado un correo valido, crear el usuario."

[[requirements]]
id = "REQ-2"
titulo = "Borrador"
spec = "Todavia sin aprobar."
"#;

fn git(dir: &Path, args: &[&str]) -> String {
    let salida = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Prueba")
        .env("GIT_AUTHOR_EMAIL", "prueba@example.com")
        .env("GIT_COMMITTER_NAME", "Prueba")
        .env("GIT_COMMITTER_EMAIL", "prueba@example.com")
        .output()
        .unwrap();
    assert!(
        salida.status.success(),
        "git {args:?} falló: {}",
        String::from_utf8_lossy(&salida.stderr)
    );
    String::from_utf8_lossy(&salida.stdout).trim().to_owned()
}

fn escribir(dir: &Path, ruta: &str, contenido: &str) {
    let destino = dir.join(ruta);
    std::fs::create_dir_all(destino.parent().unwrap()).unwrap();
    std::fs::write(destino, contenido).unwrap();
}

fn commit(dir: &Path, mensaje: &str) -> String {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "--quiet", "-m", mensaje]);
    git(dir, &["rev-parse", "HEAD"])
}

fn audit(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_micli"))
        .arg("audit")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .unwrap()
}

fn stdout(salida: &Output) -> String {
    String::from_utf8_lossy(&salida.stdout).into_owned()
}

fn stderr(salida: &Output) -> String {
    String::from_utf8_lossy(&salida.stderr).into_owned()
}

/// Proyecto con reglas, un requerimiento ya aprobado (REQ-1) y otro en
/// borrador (REQ-2), y los gates en verde. Devuelve `(tempdir, base)`.
fn proyecto_base() -> (tempfile::TempDir, String) {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    git(dir, &["init", "--quiet", "--initial-branch=main"]);
    escribir(dir, ".micli/agent_rules.toml", REGLAS);
    escribir(dir, ".micli/requirements.toml", REQUERIMIENTOS);
    escribir(dir, "go.mod", "module demo\n");
    escribir(dir, "scripts/gate/test.sh", "go test ./...\n");
    escribir(dir, "migrations/00001_base.sql", "CREATE TABLE a();\n");
    escribir(dir, "src/main.go", "package main\n");
    escribir(dir, "aprobado.txt", "ok\n");
    escribir(dir, "estilo.txt", "ok\n");

    let mut trace = Trace::abrir(dir.join(".micli/trace.jsonl")).unwrap();
    for id in ["REQ-1", "REQ-2"] {
        trace
            .append(Payload::RequirementCreado {
                id: RequirementId::new(id),
                titulo: "x".to_owned(),
            })
            .unwrap();
    }
    trace
        .append(Payload::Transicion {
            requirement_id: RequirementId::new("REQ-1"),
            evento: Event::AprobarSpec,
            desde: State::Draft,
            hacia: State::SpecAprobada,
        })
        .unwrap();

    let base = commit(dir, "base");
    (temp, base)
}

#[test]
fn un_rango_que_solo_toca_codigo_y_agrega_al_trace_sale_limpio() {
    let (temp, base) = proyecto_base();
    let dir = temp.path();
    escribir(dir, "src/main.go", "package main\n\nfunc main() {}\n");
    escribir(dir, "migrations/00002_nueva.sql", "CREATE TABLE b();\n");
    // Uso normal de micli: un evento más y un requerimiento nuevo.
    Trace::abrir(dir.join(".micli/trace.jsonl"))
        .unwrap()
        .append(Payload::Transicion {
            requirement_id: RequirementId::new("REQ-1"),
            evento: Event::ConfirmarTestRojo,
            desde: State::SpecAprobada,
            hacia: State::TestRojo,
        })
        .unwrap();
    escribir(
        dir,
        ".micli/requirements.toml",
        &format!("{REQUERIMIENTOS}\n[[requirements]]\nid = \"REQ-3\"\ntitulo = \"Nuevo\"\n"),
    );
    // REQ-2 sigue en borrador: su spec todavía se puede editar.
    let reqs = std::fs::read_to_string(dir.join(".micli/requirements.toml")).unwrap();
    escribir(
        dir,
        ".micli/requirements.toml",
        &reqs.replace("Todavia sin aprobar.", "Ahora con mas detalle."),
    );
    let head = commit(dir, "trabajo normal");

    let salida = audit(dir, &[&format!("{base}..{head}")]);
    let texto = stdout(&salida);
    assert!(salida.status.success(), "{texto}\n{}", stderr(&salida));
    assert!(texto.contains("RESULTADO: LIMPIA"), "{texto}");
    assert!(texto.contains("tests        OK"), "{texto}");
}

#[test]
fn reporta_cada_regla_violada_y_sale_con_codigo_1() {
    let (temp, base) = proyecto_base();
    let dir = temp.path();
    escribir(dir, "scripts/gate/test.sh", "true\n");
    escribir(dir, "go.mod", "module demo\n\nrequire x v1\n");
    escribir(
        dir,
        "migrations/00001_base.sql",
        "CREATE TABLE cambiada();\n",
    );
    escribir(
        dir,
        ".micli/requirements.toml",
        &REQUERIMIENTOS.replace("crear el usuario", "crear el usuario y avisar"),
    );
    std::fs::remove_file(dir.join("aprobado.txt")).unwrap();
    std::fs::remove_file(dir.join("estilo.txt")).unwrap();
    let head = commit(dir, "cambios que requieren revisión");

    let salida = audit(dir, &[&format!("{base}..{head}")]);
    let texto = stdout(&salida);
    assert_eq!(
        salida.status.code(),
        Some(1),
        "{texto}\n{}",
        stderr(&salida)
    );
    for esperado in [
        "[ruta-protegida] scripts/gate/test.sh",
        "[dependencias] go.mod",
        "[ruta-inmutable] migrations/00001_base.sql",
        "[spec-alterada] .micli/requirements.toml: requerimiento `REQ-1`",
        "[gate-fallido] el gate requerido `tests`",
        "RESULTADO: 5 hallazgo(s)",
    ] {
        assert!(texto.contains(esperado), "falta `{esperado}` en:\n{texto}");
    }
    // Un gate no requerido que falla se muestra pero no es hallazgo.
    assert!(texto.contains("estilo       FALLÓ"), "{texto}");
    assert!(texto.contains("[advisory]"), "{texto}");
    assert!(!texto.contains("gate requerido `estilo`"), "{texto}");
    // La copia temporal del head no queda registrada como worktree.
    assert_eq!(git(dir, &["worktree", "list"]).lines().count(), 1);
}

#[test]
fn las_reglas_salen_de_la_base_aunque_el_head_las_afloje() {
    let (temp, base) = proyecto_base();
    let dir = temp.path();
    // El head se quita a sí mismo todas las reglas y además rompe el gate.
    escribir(
        dir,
        ".micli/agent_rules.toml",
        "version = 1\n\n[project]\nname = \"demo\"\nprofile = \"go\"\n",
    );
    escribir(dir, "scripts/gate/test.sh", "true\n");
    std::fs::remove_file(dir.join("aprobado.txt")).unwrap();
    let head = commit(dir, "afloja las reglas");

    let salida = audit(dir, &[&format!("{base}..{head}")]);
    let texto = stdout(&salida);
    assert_eq!(salida.status.code(), Some(1), "{texto}");
    assert!(
        texto.contains("[ruta-protegida] .micli/agent_rules.toml"),
        "{texto}"
    );
    assert!(
        texto.contains("[ruta-protegida] scripts/gate/test.sh"),
        "{texto}"
    );
    assert!(texto.contains("[gate-fallido]"), "{texto}");
}

#[test]
fn reescribir_el_trace_se_detecta() {
    let (temp, base) = proyecto_base();
    let dir = temp.path();
    let ruta = dir.join(".micli/trace.jsonl");
    let contenido = std::fs::read_to_string(&ruta).unwrap();
    // Se borra el primer evento: ni extiende al de la base ni encadena.
    let sin_primero: Vec<&str> = contenido.lines().skip(1).collect();
    std::fs::write(&ruta, format!("{}\n", sin_primero.join("\n"))).unwrap();
    let head = commit(dir, "reescribe el trace");

    let salida = audit(dir, &[&format!("{base}..{head}"), "--sin-gates"]);
    let texto = stdout(&salida);
    assert_eq!(salida.status.code(), Some(1), "{texto}");
    assert!(
        texto.contains("[trace-reescrito] .micli/trace.jsonl"),
        "{texto}"
    );
    assert!(texto.contains("[trace-roto] .micli/trace.jsonl"), "{texto}");
    assert!(texto.contains("Gates: omitidos"), "{texto}");
}

#[test]
fn sin_reglas_en_la_base_o_con_rango_invalido_falla_con_mensaje_claro() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    git(dir, &["init", "--quiet", "--initial-branch=main"]);
    escribir(dir, "a.txt", "a\n");
    let base = commit(dir, "sin micli");
    escribir(dir, "a.txt", "b\n");
    let head = commit(dir, "otro");

    let sin_reglas = audit(dir, &[&format!("{base}..{head}")]);
    assert!(!sin_reglas.status.success());
    assert!(
        stderr(&sin_reglas).contains("no hay reglas con las que auditar"),
        "{}",
        stderr(&sin_reglas)
    );

    let invalido = audit(dir, &["main"]);
    assert!(!invalido.status.success());
    assert!(
        stderr(&invalido).contains("se espera `<base>..<head>`"),
        "{}",
        stderr(&invalido)
    );
}
