//! The zsh login config, mirroring `doctor/reconcile_zshrc.go`:
//! seed ~/.zshrc from the packaged template exactly once (create-new
//! only, never clobbering an existing file).

use std::io::Write as _;
use std::path::PathBuf;

pub(crate) fn reconcile_zshrc(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let shell = super::login_shell::account_login_shell(hooks);
    let shell_base = std::path::Path::new(&shell)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if shell_base != "zsh" {
        return super::ok_res(redku_i18n::t(
            "the account login shell does not need a .zshrc",
        ));
    }

    let path = PathBuf::from(crate::sys::home()).join(".zshrc");
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {
            return super::ok_res(redku_i18n::t("the zsh login config already exists"));
        }
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            return super::fail_res(redku_i18n::tf(
                "could not inspect the zsh login config: %v",
                &[&err],
            ));
        }
        Err(_) => {}
    }

    let template_path = (hooks.zshrc_template_path)();
    let template = match std::fs::read(&template_path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return super::warn_res(redku_i18n::t("the packaged zsh login template is missing"))
                .with_fix(redku_i18n::t(
                    "redku update restores the template, then redku doctor seeds ~/.zshrc",
                ));
        }
        Err(err) => {
            return super::fail_res(redku_i18n::tf(
                "could not read the packaged zsh login template: %v",
                &[&err],
            ));
        }
    };
    if check_only {
        return super::would_res(redku_i18n::t("the zsh account has no .zshrc")).with_fix(
            redku_i18n::t("redku doctor seeds it from the packaged Redku template"),
        );
    }

    use std::os::unix::fs::OpenOptionsExt as _;
    let mut file = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            return super::ok_res(redku_i18n::t("the zsh login config already exists"));
        }
        Err(err) => {
            return super::fail_res(redku_i18n::tf(
                "could not create the zsh login config: %v",
                &[&err],
            ));
        }
    };
    if let Err(err) = file.write_all(&template) {
        let _ = std::fs::remove_file(&path);
        return super::fail_res(redku_i18n::tf(
            "could not seed the zsh login config: %v",
            &[&err],
        ));
    }
    if let Err(err) = file.flush() {
        let _ = std::fs::remove_file(&path);
        return super::fail_res(redku_i18n::tf(
            "could not finish the zsh login config: %v",
            &[&err],
        ));
    }
    super::fixed_res(redku_i18n::t(
        "seeded the missing zsh login config from the packaged Redku template",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doctor::user_context::DoctorUser;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use std::rc::Rc;

    fn zsh_hooks(passwd: &std::path::Path, template: &std::path::Path) -> super::super::Hooks {
        super::super::Hooks {
            account_passwd_path: Rc::new({
                let passwd = passwd.to_string_lossy().into_owned();
                move || passwd.clone()
            }),
            zshrc_template_path: Rc::new({
                let template = template.to_string_lossy().into_owned();
                move || template.clone()
            }),
            current_user: Rc::new(|| {
                Ok(DoctorUser {
                    username: "desktop".to_string(),
                    uid: "1000".to_string(),
                    gid: "1000".to_string(),
                    home_dir: "/home/desktop".to_string(),
                })
            }),
            ..super::super::Hooks::default()
        }
    }

    fn fixture(shell: &str) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let root = temp_dir("zshrc-fixture");
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let passwd = root.join("passwd");
        std::fs::write(
            &passwd,
            format!("desktop:x:1000:1000::/home/desktop:{shell}\n"),
        )
        .unwrap();
        let template = root.join("zshrc-template");
        std::fs::write(&template, "# redku zshrc\n").unwrap();
        (home, passwd, template)
    }

    #[test]
    fn zshrc_seeds_missing_file() {
        let _lock = env_lock();
        let (home, passwd, template) = fixture("/usr/bin/zsh");
        let _guard = EnvGuard::set(&[("HOME", &home.to_string_lossy())]);
        let hooks = zsh_hooks(&passwd, &template);
        let result = reconcile_zshrc(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert_eq!(
            std::fs::read_to_string(home.join(".zshrc")).unwrap(),
            "# redku zshrc\n"
        );
    }

    #[test]
    fn zshrc_leaves_existing_file_alone() {
        let _lock = env_lock();
        let (home, passwd, template) = fixture("/usr/bin/zsh");
        std::fs::write(home.join(".zshrc"), "# mine\n").unwrap();
        let _guard = EnvGuard::set(&[("HOME", &home.to_string_lossy())]);
        let hooks = zsh_hooks(&passwd, &template);
        let result = reconcile_zshrc(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert_eq!(
            std::fs::read_to_string(home.join(".zshrc")).unwrap(),
            "# mine\n"
        );
    }

    #[test]
    fn zshrc_skips_other_shells_and_missing_template() {
        let _lock = env_lock();
        let (home, passwd, template) = fixture("/usr/bin/fish");
        let _guard = EnvGuard::set(&[("HOME", &home.to_string_lossy())]);
        let hooks = zsh_hooks(&passwd, &template);
        let result = reconcile_zshrc(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(!home.join(".zshrc").exists());

        let missing = home.join("no-template");
        let (_home2, passwd2, _template2) = fixture("/usr/bin/zsh");
        let hooks = zsh_hooks(&passwd2, &missing);
        let result = reconcile_zshrc(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        assert!(result.detail.contains("template is missing"), "{result:?}");
    }
}
