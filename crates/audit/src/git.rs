//! Acceso a git por línea de comandos. Es el único punto del crate que
//! lanza procesos; los chequeos trabajan contra el trait [`Repo`].

use crate::AuditError;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Qué le pasó a un archivo dentro del rango.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TipoCambio {
    Agregado,
    Modificado,
    Borrado,
    /// Cualquier otro estado que git reporte (cambio de tipo, sin fusionar…).
    Otro(char),
}

impl TipoCambio {
    fn desde_letra(letra: char) -> Self {
        match letra {
            'A' => Self::Agregado,
            'M' => Self::Modificado,
            'D' => Self::Borrado,
            otra => Self::Otro(otra),
        }
    }

    /// Verdadero si el cambio altera contenido que ya existía en la base.
    pub fn altera_lo_existente(self) -> bool {
        !matches!(self, Self::Agregado)
    }
}

impl std::fmt::Display for TipoCambio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Agregado => write!(f, "agregado"),
            Self::Modificado => write!(f, "modificado"),
            Self::Borrado => write!(f, "borrado"),
            Self::Otro(letra) => write!(f, "estado `{letra}`"),
        }
    }
}

/// Un archivo cambiado dentro del rango. La ruta es relativa a la raíz del
/// repositorio y usa `/` como separador, tal como la reporta git.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cambio {
    pub ruta: String,
    pub tipo: TipoCambio,
}

/// Un rango ya resuelto a commits concretos (SHA completos).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rango {
    /// De aquí salen las reglas.
    pub base: String,
    /// Lo que se audita.
    pub head: String,
    /// Ancestro común: desde aquí se mide lo que el rango cambió.
    pub merge_base: String,
}

/// Lo que los chequeos necesitan saber de un repositorio.
pub trait Repo {
    /// Archivos que cambiaron entre `desde` y `hasta` y cuya ruta cumple
    /// alguno de los `patrones` (globs con `*` y `**`). Sin patrones no hay
    /// nada que buscar: devuelve vacío. Un renombre se reporta como un
    /// borrado más un agregado.
    fn cambios(
        &self,
        desde: &str,
        hasta: &str,
        patrones: &[String],
    ) -> Result<Vec<Cambio>, AuditError>;

    /// Contenido de `ruta` en el commit `rev`, o `None` si no existe ahí.
    fn leer(&self, rev: &str, ruta: &str) -> Result<Option<String>, AuditError>;
}

/// Repositorio git en disco, consultado con el binario `git`.
#[derive(Debug, Clone)]
pub struct GitCli {
    dir: PathBuf,
}

impl GitCli {
    pub fn nuevo(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn comando(&self, args: &[&str]) -> Command {
        let mut comando = Command::new("git");
        // `-C` antes que nada: todas las rutas son relativas al repositorio.
        comando.arg("-C").arg(&self.dir).args(args);
        comando
    }

    /// Corre git y devuelve su salida estándar; falla si git sale con error.
    fn correr(&self, args: &[&str]) -> Result<Vec<u8>, AuditError> {
        let salida = self
            .comando(args)
            .output()
            .map_err(AuditError::GitNoEjecutable)?;
        if !salida.status.success() {
            return Err(AuditError::Git {
                args: args.join(" "),
                exit_code: salida.status.code(),
                stderr: String::from_utf8_lossy(&salida.stderr).trim().to_owned(),
            });
        }
        Ok(salida.stdout)
    }

    fn correr_texto(&self, args: &[&str]) -> Result<String, AuditError> {
        Ok(String::from_utf8_lossy(&self.correr(args)?)
            .trim()
            .to_owned())
    }

    /// Resuelve una revisión a su commit; rechaza lo que no sea un commit.
    fn commit(&self, rev: &str) -> Result<String, AuditError> {
        self.correr_texto(&["rev-parse", "--verify", &format!("{rev}^{{commit}}")])
    }

    /// Resuelve `<base>..<head>` a commits concretos y calcula su ancestro
    /// común. Falla si alguna revisión no existe o si no comparten historia.
    pub fn resolver_rango(&self, rango: &str) -> Result<Rango, AuditError> {
        let invalido = || AuditError::RangoInvalido(rango.to_owned());
        // `a...b` también contiene `..`: se rechaza para no adivinar.
        if rango.contains("...") {
            return Err(invalido());
        }
        let (base, head) = rango.split_once("..").ok_or_else(invalido)?;
        if base.trim().is_empty() || head.trim().is_empty() {
            return Err(invalido());
        }
        let base = self.commit(base.trim())?;
        let head = self.commit(head.trim())?;
        let merge_base = self.correr_texto(&["merge-base", &base, &head])?;
        Ok(Rango {
            base,
            head,
            merge_base,
        })
    }

    /// Ruta del directorio del proyecto dentro del repositorio: vacía si es
    /// la raíz, o `sub/dir/` si el proyecto vive en un subdirectorio.
    pub fn prefijo(&self) -> Result<String, AuditError> {
        self.correr_texto(&["rev-parse", "--show-prefix"])
    }

    /// Deja una copia limpia de `rev` en `destino` (un worktree separado),
    /// para correr gates sin tocar el árbol de trabajo de nadie.
    pub fn crear_worktree(&self, rev: &str, destino: &Path) -> Result<(), AuditError> {
        let destino = destino.display().to_string();
        self.correr(&["worktree", "add", "--detach", "--quiet", &destino, rev])?;
        Ok(())
    }

    /// Elimina un worktree creado con [`GitCli::crear_worktree`].
    pub fn quitar_worktree(&self, destino: &Path) -> Result<(), AuditError> {
        let destino = destino.display().to_string();
        self.correr(&["worktree", "remove", "--force", &destino])?;
        Ok(())
    }
}

impl Repo for GitCli {
    fn cambios(
        &self,
        desde: &str,
        hasta: &str,
        patrones: &[String],
    ) -> Result<Vec<Cambio>, AuditError> {
        // Sin pathspec, `git diff` devolvería TODO el rango.
        if patrones.is_empty() {
            return Ok(Vec::new());
        }
        // `:(glob)` hace que git interprete `*` y `**` como en .gitignore,
        // así el crate no necesita su propio motor de globs.
        let pathspecs: Vec<String> = patrones.iter().map(|p| format!(":(glob){p}")).collect();
        // `--relative`: solo lo que está bajo el directorio del proyecto, con
        // rutas relativas a él (el proyecto puede ser un subdirectorio).
        let mut args = vec![
            "diff",
            "--name-status",
            "--no-renames",
            "--relative",
            "-z",
            desde,
            hasta,
            "--",
        ];
        args.extend(pathspecs.iter().map(String::as_str));
        parsear_name_status(&self.correr(&args)?)
    }

    fn leer(&self, rev: &str, ruta: &str) -> Result<Option<String>, AuditError> {
        // `./`: la ruta es relativa al directorio del proyecto, no a la raíz
        // del repositorio.
        let objeto = format!("{rev}:./{ruta}");
        // `cat-file -e` responde por código de salida, sin depender del
        // idioma de los mensajes de git.
        let existe = self
            .comando(&["cat-file", "-e", &objeto])
            .output()
            .map_err(AuditError::GitNoEjecutable)?
            .status
            .success();
        if !existe {
            return Ok(None);
        }
        let contenido = self.correr(&["show", &objeto])?;
        Ok(Some(String::from_utf8_lossy(&contenido).into_owned()))
    }
}

/// Parsea la salida de `git diff --name-status -z --no-renames`: pares
/// `<letra>\0<ruta>\0`.
fn parsear_name_status(salida: &[u8]) -> Result<Vec<Cambio>, AuditError> {
    let texto = String::from_utf8_lossy(salida);
    let mut campos = texto.split('\0').filter(|c| !c.is_empty());
    let mut cambios = Vec::new();
    while let Some(estado) = campos.next() {
        let letra = estado
            .chars()
            .next()
            .ok_or_else(|| AuditError::SalidaIlegible("estado vacío".to_owned()))?;
        let ruta = campos.next().ok_or_else(|| {
            AuditError::SalidaIlegible(format!("el estado `{estado}` no trae ruta"))
        })?;
        cambios.push(Cambio {
            ruta: ruta.to_owned(),
            tipo: TipoCambio::desde_letra(letra),
        });
    }
    Ok(cambios)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsea_pares_estado_ruta_separados_por_nul() {
        let cambios =
            parsear_name_status(b"M\0go.mod\0A\0docs/con espacio.md\0D\0viejo.txt\0").unwrap();
        assert_eq!(
            cambios,
            vec![
                Cambio {
                    ruta: "go.mod".to_owned(),
                    tipo: TipoCambio::Modificado
                },
                Cambio {
                    ruta: "docs/con espacio.md".to_owned(),
                    tipo: TipoCambio::Agregado
                },
                Cambio {
                    ruta: "viejo.txt".to_owned(),
                    tipo: TipoCambio::Borrado
                },
            ]
        );
    }

    #[test]
    fn salida_vacia_es_sin_cambios_y_estado_sin_ruta_es_error() {
        assert!(parsear_name_status(b"").unwrap().is_empty());
        assert!(matches!(
            parsear_name_status(b"M\0"),
            Err(AuditError::SalidaIlegible(_))
        ));
    }

    #[test]
    fn solo_agregar_no_altera_lo_existente() {
        assert!(!TipoCambio::Agregado.altera_lo_existente());
        assert!(TipoCambio::Modificado.altera_lo_existente());
        assert!(TipoCambio::Borrado.altera_lo_existente());
        assert!(TipoCambio::Otro('T').altera_lo_existente());
    }
}
