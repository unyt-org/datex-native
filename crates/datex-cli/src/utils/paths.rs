use std::path::PathBuf;

pub fn get_datex_base_dir() -> Option<PathBuf> {
    home::home_dir().map(|mut path| {
        path.push(".datex");
        path
    })
    // create the directory if it doesn't exist
    .and_then(|path| {
        if !path.exists() {
            std::fs::create_dir_all(&path).ok()?;
        }
        Some(path)
    })
}
