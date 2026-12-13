//! Windows equivalents of private file and directory modes.

use std::fs::File;
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use crate::{Result, StorageError};

/// Create a private directory whose children inherit only the user's grant.
pub fn create_dir(path: &Path) -> Result<File> {
    std::fs::create_dir_all(path)
        .map_err(|source| StorageError::io("create directory", path, source))?;
    let dir = pin(path, true)?;
    set_acl(&[path])?;
    Ok(dir)
}

/// Replace inherited and explicit permissions with a single current-user grant.
pub fn restrict(paths: &[&Path]) -> Result<Vec<File>> {
    let handles = paths
        .iter()
        .map(|path| pin(path, false))
        .collect::<Result<_>>()?;
    set_acl(paths)?;
    Ok(handles)
}

/// Keep new files exclusive until their inherited permissions are removed.
pub(crate) fn create_new(path: &Path) -> io::Result<File> {
    File::options()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(path)
}

/// Deny rename/deletion while checking the final component and setting its
/// ACL by name. Keep the handles until the caller has opened the files.
pub(crate) fn pin(path: &Path, directory: bool) -> Result<File> {
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    let inspect = |source| StorageError::io("inspect", path, source);
    let file = File::options()
        .read(true)
        .share_mode(3) // FILE_SHARE_READ | FILE_SHARE_WRITE
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .map_err(inspect)?;
    let metadata = file.metadata().map_err(inspect)?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(inspect(io::Error::other("refusing a reparse point")));
    }
    if metadata.is_dir() != directory {
        return Err(inspect(io::Error::other("unexpected file type")));
    }
    Ok(file)
}

/// Call with every path held open by pin or create_new.
pub(crate) fn set_acl(paths: &[&Path]) -> Result<()> {
    let Some(&first) = paths.first() else {
        return Ok(());
    };
    let restrict = |source| StorageError::io("restrict access to", first, source);
    let root = std::env::var_os("SystemRoot")
        .ok_or_else(|| restrict(io::Error::other("missing SystemRoot")))?;
    let mut command = std::process::Command::new(
        Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
    );
    spark_common::configure_background_command(&mut command);
    for (i, &path) in paths.iter().enumerate() {
        command.env(
            format!("SPARK_PRIVATE_{i}"),
            std::fs::canonicalize(path)
                .map_err(|source| StorageError::io("resolve", path, source))?,
        );
    }

    // Replace the entire DACL in one operation per object. icacls /grant:r
    // would preserve explicit grants to other accounts. Paths are data only.
    let output = command
        .env("SPARK_PRIVATE_COUNT", paths.len().to_string())
        .args(["-NoProfile", "-NonInteractive", "-Command", r#"
$ErrorActionPreference = 'Stop'
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$access = [Security.AccessControl.AccessControlSections]::Access
for ($i = 0; $i -lt [int]$env:SPARK_PRIVATE_COUNT; $i++) {
    $path = [Environment]::GetEnvironmentVariable('SPARK_PRIVATE_' + $i)
    $type = [IO.File]
    $flags = ''
    if ([IO.Directory]::Exists($path)) {
        $type = [IO.Directory]
        $flags = 'OICI'
    }
    $acl = $type::GetAccessControl($path)
    $owner = $acl.GetOwner([Security.Principal.SecurityIdentifier]).Value
    if ($owner -notin $sid,'S-1-5-18','S-1-5-32-544') { throw "Unexpected owner of $path" }
    $acl.SetSecurityDescriptorSddlForm("D:P(A;$flags;FA;;;$sid)", $access)
    $type::SetAccessControl($path, $acl)
    $actual = $type::GetAccessControl($path)
    $rules = $actual.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])
    if (!$actual.AreAccessRulesProtected -or $rules.Count -ne 1 -or $rules[0].IsInherited -or
        $rules[0].IdentityReference.Value -ne $sid -or $rules[0].AccessControlType -ne 'Allow' -or
        $rules[0].FileSystemRights -ne 'FullControl' -or ($flags -and [int]$rules[0].InheritanceFlags -ne 3)) {
        throw "Could not verify private permissions on $path"
    }
}
"#])
        .output()
        .map_err(restrict)?;
    if !output.status.success() {
        return Err(restrict(io::Error::other(format!(
            "PowerShell {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ))));
    }
    Ok(())
}
