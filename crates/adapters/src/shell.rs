//! Interactive bash in a worktree. Used for manual work and by the VM tests.

use crate::Adapter;

#[derive(Debug, Clone, Copy)]
pub struct Shell;

impl Adapter for Shell {
    fn name(&self) -> &'static str {
        "shell"
    }

    fn description(&self) -> &'static str {
        "Interactive bash (no AI); the prompt is typed as the first command"
    }

    fn needs_login(&self) -> bool {
        false
    }

    fn start_command(&self, _prompt: Option<&str>) -> Vec<String> {
        vec!["bash".to_owned(), "-i".to_owned()]
    }

    fn resume_command(&self) -> Vec<String> {
        self.start_command(None)
    }

    fn initial_input(&self, prompt: Option<&str>) -> Option<String> {
        prompt.map(str::to_owned)
    }
}
