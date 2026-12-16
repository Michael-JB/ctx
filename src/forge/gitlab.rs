use std::path::Path;

use super::Forge;

pub struct GitLab;

impl Forge for GitLab {
    fn open_pr(&self, dir: &Path) -> Result<(), String> {
        super::run_cli(dir, &["glab", "mr", "view", "--web"])
    }
}
