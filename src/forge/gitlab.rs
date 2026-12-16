use super::Forge;

pub struct GitLab;

impl Forge for GitLab {
    fn pr_view_command(&self) -> Vec<String> {
        ["glab", "mr", "view", "--web"].map(str::to_string).to_vec()
    }
}
