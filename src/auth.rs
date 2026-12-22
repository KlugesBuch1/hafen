use std::{fs, path::Path};

use argon2::{Argon2, password_hash::PasswordHasher};

/// Asks for a new password and stores its hash.
pub fn set_password(path: &Path) -> Result<(), String> {
    let ask = |prompt| rpassword::prompt_password(prompt).map_err(|e| e.to_string());
    let password = ask("New password: ")?;
    if password.chars().count() < 8 {
        return Err("use at least 8 characters".into());
    }
    if password != ask("Repeat it: ")? {
        return Err("the passwords don't match".into());
    }
    let hash = Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|e| e.to_string())?;
    fs::write(path, hash.to_string()).map_err(|e| format!("{}: {e}", path.display()))?;
    println!("saved to {}, restart hafen to use it", path.display());
    Ok(())
}
