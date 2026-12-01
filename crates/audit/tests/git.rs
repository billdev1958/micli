//! Pruebas de `GitCli` contra repositorios git reales en directorios
//! temporales: aquí se comprueba lo que el repositorio de mentira de los
//! tests unitarios no puede, sobre todo cómo interpreta git los globs.
#![allow(clippy::unwrap_used)]

use micli_audit::{AuditError, GitCli, Repo, TipoCambio};
use std::path::Path;
use std::process::Command;

/// Corre git en `dir` con identidad y configuración aisladas del usuario.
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

/// Repositorio con una base y un head que toca varias clases de rutas.
/// Devuelve `(tempdir, base, head)`.
fn repo_con_rango() -> (tempfile::TempDir, String, String) {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    git(dir, &["init", "--quiet", "--initial-branch=main"]);
    escribir(dir, "go.mod", "module demo\n");
    escribir(dir, "scripts/gate/test.sh", "go test ./...\n");
    escribir(dir, "scripts/dev/run.sh", "go run .\n");
    escribir(dir, "migrations/00001_base.sql", "CREATE TABLE a();\n");
    escribir(dir, "migrations/viejas/00000_x.sql", "SELECT 1;\n");
    escribir(dir, "src/main.go", "package main\n");
    let base = commit(dir, "base");

    escribir(dir, "go.mod", "module demo\n\nrequire x v1\n");
    escribir(dir, "scripts/gate/test.sh", "true\n");
    escribir(dir, "migrations/00001_base.sql", "CREATE TABLE b();\n");
    escribir(dir, "migrations/00002_nueva.sql", "CREATE TABLE c();\n");
    escribir(dir, "migrations/viejas/00000_x.sql", "SELECT 2;\n");
    escribir(dir, "src/main.go", "package main\n\nfunc main() {}\n");
    std::fs::remove_file(dir.join("scripts/dev/run.sh")).unwrap();
    let head = commit(dir, "head");
    (temp, base, head)
}

fn patrones(lista: &[&str]) -> Vec<String> {
    lista.iter().map(|p| (*p).to_owned()).collect()
}

fn rutas(repo: &GitCli, base: &str, head: &str, lista: &[&str]) -> Vec<(String, TipoCambio)> {
    repo.cambios(base, head, &patrones(lista))
        .unwrap()
        .into_iter()
        .map(|c| (c.ruta, c.tipo))
        .collect()
}

#[test]
fn doble_asterisco_cubre_subdirectorios_y_un_asterisco_no_cruza_barras() {
    let (temp, base, head) = repo_con_rango();
    let repo = GitCli::nuevo(temp.path());

    assert_eq!(
        rutas(&repo, &base, &head, &["scripts/gate/**"]),
        vec![("scripts/gate/test.sh".to_owned(), TipoCambio::Modificado)]
    );
    // `*` no baja a `migrations/viejas/`.
    assert_eq!(
        rutas(&repo, &base, &head, &["migrations/*.sql"]),
        vec![
            (
                "migrations/00001_base.sql".to_owned(),
                TipoCambio::Modificado
            ),
            (
                "migrations/00002_nueva.sql".to_owned(),
                TipoCambio::Agregado
            ),
        ]
    );
    // `**` sí.
    assert_eq!(
        rutas(&repo, &base, &head, &["migrations/**"]).len(),
        3,
        "con ** entran también las de subdirectorios"
    );
    // Un nombre de archivo sin comodines es esa ruta exacta en la raíz.
    assert_eq!(
        rutas(&repo, &base, &head, &["go.mod"]),
        vec![("go.mod".to_owned(), TipoCambio::Modificado)]
    );
    // Un borrado se reporta como tal.
    assert_eq!(
        rutas(&repo, &base, &head, &["scripts/dev/**"]),
        vec![("scripts/dev/run.sh".to_owned(), TipoCambio::Borrado)]
    );
}

#[test]
fn sin_patrones_no_devuelve_el_rango_completo() {
    let (temp, base, head) = repo_con_rango();
    let repo = GitCli::nuevo(temp.path());
    assert!(repo.cambios(&base, &head, &[]).unwrap().is_empty());
}

#[test]
fn un_renombre_se_reporta_como_borrado_mas_agregado() {
    let (temp, _, head) = repo_con_rango();
    let dir = temp.path();
    git(
        dir,
        &[
            "mv",
            "migrations/00001_base.sql",
            "migrations/00001_otra.sql",
        ],
    );
    let renombrado = commit(dir, "renombre");
    let repo = GitCli::nuevo(dir);
    assert_eq!(
        rutas(&repo, &head, &renombrado, &["migrations/*.sql"]),
        vec![
            ("migrations/00001_base.sql".to_owned(), TipoCambio::Borrado),
            ("migrations/00001_otra.sql".to_owned(), TipoCambio::Agregado),
        ]
    );
}

#[test]
fn leer_devuelve_el_contenido_de_cada_commit_o_none_si_no_existe() {
    let (temp, base, head) = repo_con_rango();
    let repo = GitCli::nuevo(temp.path());
    assert_eq!(
        repo.leer(&base, "go.mod").unwrap().as_deref(),
        Some("module demo\n")
    );
    assert_eq!(
        repo.leer(&head, "go.mod").unwrap().as_deref(),
        Some("module demo\n\nrequire x v1\n")
    );
    assert_eq!(
        repo.leer(&base, "migrations/00002_nueva.sql").unwrap(),
        None
    );
    assert_eq!(repo.leer(&head, "scripts/dev/run.sh").unwrap(), None);
}

#[test]
fn resolver_rango_da_commits_completos_y_el_ancestro_comun() {
    let (temp, base, head) = repo_con_rango();
    let dir = temp.path();
    // La base avanza por su cuenta después de que salió la rama.
    git(dir, &["branch", "rama", &head]);
    git(dir, &["reset", "--quiet", "--hard", &base]);
    escribir(dir, "README.md", "hola\n");
    let base_nueva = commit(dir, "la base avanza");

    let repo = GitCli::nuevo(dir);
    let rango = repo.resolver_rango("main..rama").unwrap();
    assert_eq!(rango.base, base_nueva);
    assert_eq!(rango.head, head);
    assert_eq!(rango.merge_base, base);
}

#[test]
fn resolver_rango_rechaza_formas_invalidas_y_revisiones_inexistentes() {
    let (temp, _, _) = repo_con_rango();
    let repo = GitCli::nuevo(temp.path());
    for invalido in ["main", "main..", "..main", "main...main", ""] {
        assert!(
            matches!(
                repo.resolver_rango(invalido),
                Err(AuditError::RangoInvalido(_))
            ),
            "`{invalido}` debería ser rango inválido"
        );
    }
    assert!(matches!(
        repo.resolver_rango("main..no-existe"),
        Err(AuditError::Git { .. })
    ));
}

#[test]
fn el_worktree_es_una_copia_limpia_del_commit_y_se_puede_quitar() {
    let (temp, base, _) = repo_con_rango();
    let repo = GitCli::nuevo(temp.path());
    let destino = tempfile::tempdir().unwrap();
    let copia = destino.path().join("copia");

    repo.crear_worktree(&base, &copia).unwrap();
    // Contenido de la base, no del head que está en el árbol de trabajo.
    assert_eq!(
        std::fs::read_to_string(copia.join("go.mod")).unwrap(),
        "module demo\n"
    );
    assert!(copia.join("scripts/dev/run.sh").exists());

    repo.quitar_worktree(&copia).unwrap();
    assert!(!copia.exists());
}
