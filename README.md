# git-up

A tool to help syncing repositories, automatically. Useful for swapping between machines.

This application leverages git and a file-sync provider to perform the sync. To achieve this, for each repository, a bare git repository is created in `$XDG_DATA_HOME`, and a remote added to the repo, locally.

A sync is performed via the "sync" command, this switches to the branch "gitup"
