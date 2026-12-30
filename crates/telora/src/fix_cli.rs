use clap::Args;
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

#[derive(Args)]
#[command(
    after_help = "Examples:\n  telora fix src\n  telora fix --check src tests\n  telora fix --stdout src/lib.telora\n  cat src/lib.telora | telora fix -"
)]
pub(crate) struct FixArgs {
    /// Files or directories to migrate recursively (default: current directory); '-' reads stdin.
    #[arg(value_name = "PATH", default_value = ".")]
    paths: Vec<PathBuf>,
    /// Report files needing fixes without writing; exit 1 if fixes are needed.
    #[arg(long, conflicts_with = "stdout")]
    check: bool,
    /// Print a single fixed file instead of writing it.
    #[arg(long)]
    stdout: bool,
}

pub(crate) fn run(context: PathBuf, args: FixArgs) -> Result<i32, String> {
    if args.paths.iter().any(|path| path == Path::new("-")) {
        if args.paths.len() != 1 {
            return Err("stdin ('-') must be the only fix path".into());
        }
        let mut source = String::new();
        io::stdin()
            .read_to_string(&mut source)
            .map_err(|e| format!("cannot read stdin: {e}"))?;
        let result =
            telora_core::source_fix::fix(&source).map_err(|e| format!("<stdin>: {e}"))?;
        return finish_stdout(&result.output, result.fixes, args.check);
    }
    let mut files = BTreeSet::new();
    for path in &args.paths {
        collect(&context.join(path), &mut files, true)?;
    }
    if args.stdout && files.len() != 1 {
        return Err("--stdout requires exactly one .telora file".into());
    }
    // Validate and compute all fixes in the batch before writing any source.
    let mut changes = Vec::new();
    for path in files {
        let source = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let result = telora_core::source_fix::fix(&source)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if args.stdout {
            return finish_stdout(&result.output, result.fixes, false);
        }
        if result.fixes > 0 && source != result.output {
            changes.push((path, result.output, result.fixes));
        }
    }
    if args.check {
        for (path, _, fixes) in &changes {
            eprintln!("Would fix {} ({fixes} fixes)", path.display());
        }
        return Ok(i32::from(!changes.is_empty()));
    }
    for (path, output, _) in changes {
        let permissions = fs::metadata(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?
            .permissions();
        let parent = path.parent().ok_or("source has no parent directory")?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        temporary
            .write_all(output.as_bytes())
            .map_err(|e| format!("{}: {e}", path.display()))?;
        temporary
            .as_file()
            .set_permissions(permissions)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        temporary
            .persist(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(0)
}

fn finish_stdout(output: &str, fixes: usize, check: bool) -> Result<i32, String> {
    if check {
        if fixes > 0 {
            eprintln!("Would fix <stdin> ({fixes} fixes)");
        }
        return Ok(i32::from(fixes > 0));
    }
    io::stdout()
        .lock()
        .write_all(output.as_bytes())
        .map_err(|e| format!("cannot write fixed source: {e}"))?;
    Ok(0)
}

fn collect(path: &Path, files: &mut BTreeSet<PathBuf>, explicit: bool) -> Result<(), String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        if explicit {
            return Err(format!(
                "{}: fix paths must not be symbolic links",
                path.display()
            ));
        }
        return Ok(());
    }
    if meta.is_file() {
        if path
            .extension()
            .is_some_and(|extension| extension == "telora")
        {
            files.insert(
                path.canonicalize()
                    .map_err(|e| format!("{}: {e}", path.display()))?,
            );
        } else if explicit {
            return Err(format!(
                "{}: expected a .telora source file",
                path.display()
            ));
        }
    } else if meta.is_dir() {
        let entries = fs::read_dir(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut paths = entries
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        paths.sort();
        for path in paths {
            let name = path.file_name().unwrap().to_string_lossy();
            if name.starts_with('.') || matches!(name.as_ref(), "target" | "node_modules") {
                continue;
            }
            collect(&path, files, false)?;
        }
    } else if explicit {
        return Err(format!(
            "{}: expected a regular file or directory",
            path.display()
        ));
    }
    Ok(())
}
