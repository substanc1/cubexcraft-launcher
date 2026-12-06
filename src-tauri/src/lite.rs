//! Лёгкий режим: файл config/cubexcraft-lite.properties в папке ПК-профиля CubeXCraft.
//! Формат построчный key=value; ключ lite = true/false. Остальные ключи сохраняются как есть.

use std::path::{Path, PathBuf};

/// папка ПК-профиля CubeXCraft внутри папки обновлений
pub fn pc_dir(updates: &Path) -> PathBuf {
    updates.join("CubeXCraft")
}

/// файл лёгкого режима в папке профиля
pub fn file(dir: &Path) -> PathBuf {
    dir.join("config").join("cubexcraft-lite.properties")
}

/// значение lite из текста; нет ключа или значение не true/false - None
pub fn parse(text: &str) -> Option<bool> {
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            if k.trim() == "lite" {
                return match v.trim() {
                    "true" => Some(true),
                    "false" => Some(false),
                    _ => None,
                };
            }
        }
    }
    None
}

/// значение lite из файла профиля; нет файла или ошибка чтения - None
pub fn read(dir: &Path) -> Option<bool> {
    std::fs::read_to_string(file(dir))
        .ok()
        .and_then(|t| parse(&t))
}

/// заменяет (или добавляет) строку lite=..., остальные строки сохраняет в порядке; конец с \n
pub fn merge(text: &str, lite: bool) -> String {
    let new_line = format!("lite={lite}");
    let mut out: Vec<String> = Vec::new();
    let mut placed = false;
    for line in text.lines() {
        let is_lite = line
            .split_once('=')
            .map(|(k, _)| k.trim() == "lite")
            .unwrap_or(false);
        if is_lite {
            if !placed {
                out.push(new_line.clone());
                placed = true;
            }
        } else {
            out.push(line.to_string());
        }
    }
    if !placed {
        out.push(new_line);
    }
    let mut s = out.join("\n");
    s.push('\n');
    s
}

/// пишет lite в файл профиля: через tmp и rename, при ошибке 3 повтора, потом прямая запись
pub fn write(dir: &Path, lite: bool) -> std::io::Result<()> {
    std::fs::create_dir_all(dir.join("config"))?;
    let target = file(dir);
    let tmp = target.with_file_name("cubexcraft-lite.properties.tmp-launcher");
    let text = std::fs::read_to_string(&target).unwrap_or_default();
    let merged = merge(&text, lite);
    let attempt = || std::fs::write(&tmp, &merged).and_then(|_| std::fs::rename(&tmp, &target));
    if attempt().is_ok() {
        return Ok(());
    }
    for _ in 0..3 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        if attempt().is_ok() {
            return Ok(());
        }
    }
    std::fs::write(&target, &merged)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let d = std::env::temp_dir().join(format!("cxl-lite-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn parse_cases() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("prevParticles=minimal\n"), None);
        assert_eq!(parse("lite=maybe\n"), None);
        assert_eq!(parse("lite=TRUE\n"), None);
        assert_eq!(parse("lite=true\n"), Some(true));
        assert_eq!(parse("lite = true\n"), Some(true));
        assert_eq!(parse("lite=false\r\nprevParticles=x\r\n"), Some(false));
    }

    #[test]
    fn merge_keeps_others() {
        assert_eq!(merge("prevParticles=minimal\n", true), "prevParticles=minimal\nlite=true\n");
        assert_eq!(merge("lite=true\nprevParticles=minimal\n", false), "lite=false\nprevParticles=minimal\n");
        assert_eq!(merge("", false), "lite=false\n");
    }

    #[test]
    fn read_missing_is_none() {
        let d = tmp_dir("none");
        assert_eq!(read(&d), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn write_creates_and_keeps_others() {
        let d = tmp_dir("write");
        write(&d, true).unwrap();
        assert_eq!(read(&d), Some(true));
        std::fs::write(file(&d), "prevParticles=minimal\nlite=true\n").unwrap();
        write(&d, false).unwrap();
        assert_eq!(read(&d), Some(false));
        let text = std::fs::read_to_string(file(&d)).unwrap();
        assert!(text.contains("prevParticles=minimal"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
