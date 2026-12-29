use spark_common::paths::Environment;
use std::path::PathBuf;

pub(crate) fn home(env: &impl Environment) -> Result<PathBuf, String> {
    let home = spark_common::paths::user_home_dir_with_env(env)
        .filter(|path| path.is_absolute() && path.to_str().is_some())
        .ok_or("Spark Preview requires an absolute UTF-8 home directory.")?;
    let preview = home.join(".spark-preview");
    if preview.is_symlink() {
        return Err(format!(
            "Spark Preview won't open a symlink at {}.",
            preview.display()
        ));
    }
    Ok(preview)
}

#[test]
fn preview_ignores_inherited_spark_home_and_refuses_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let preview = dir.path().join(".spark-preview");
    let env = [
        ("HOME".into(), dir.path().to_str().unwrap().to_owned()),
        ("SPARK_HOME".into(), "~/.spark".into()),
    ];
    assert_eq!(home(&env).unwrap(), preview);
    assert!(home(&[("HOME".into(), "relative".into())]).is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.path().join(".spark"), &preview).unwrap();
        assert!(home(&env).unwrap_err().contains("symlink"));
    }
}
