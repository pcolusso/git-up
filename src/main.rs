use anyhow::Context;
use anyhow::Result;
use chrono::Local;
use clap::{Parser, Subcommand};
use git2::StashFlags;
use git2::StatusOptions;
use git2::{
    AnnotatedCommit, BranchType, IndexAddOption, ObjectType, PushOptions, Repository,
    build::CheckoutBuilder,
};
use std::ffi::OsString;
use std::{env, path::PathBuf};

#[derive(Parser)]
#[command(version, about, long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    Init,
    Sync,
}

fn get_repo_details() -> Result<(Repository, OsString)> {
    let repo = Repository::discover(".")?;
    let workdir = repo
        .workdir()
        .context("Repository does not have a working directory")?;
    let repo_name = workdir
        .file_name()
        .context("Unable to determine repository name from working directory")?
        .to_os_string();
    println!("Identified repo {repo_name:?}");
    Ok((repo, repo_name))
}

fn data_root() -> Result<PathBuf> {
    env::var_os("XDG_DATA_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .map(|home| home.join(".local/share"))
        })
        .context("Neither XDG_DATA_DIR nor HOME is set")
}

fn has_uncommitted_changes(repo: &Repository) -> Result<bool> {
    let mut opts = StatusOptions::new();
    // opts.include_untracked(true)
    //     .recurse_untracked_dirs(true);

    let statuses = repo.statuses(Some(&mut opts))?;
    Ok(!statuses.is_empty())
}

fn sync_repository() -> Result<()> {
    let (mut repo, repo_name) = get_repo_details()?;

    let gitup_repo_path = data_root()?.join("gitup").join(&repo_name);
    Repository::open(&gitup_repo_path).context("Remote repository doesn't exist")?;
    {
        // Check if we have the remote earlier.
        repo
            .find_remote("gitup")
            .context("Repository does not appear to have the remote configured.")?;
    }


    let original_branch = repo
        .head()
        .ok()
        .and_then(|h| h.shorthand().map(str::to_string));

    let mut created_stash = false;
    if has_uncommitted_changes(&repo)? {
        println!("You have uncommited changes, stashing them...");
        let sig = repo.signature()?;
        repo.stash_save(&sig, "gitup autosync", Some(StashFlags::INCLUDE_UNTRACKED))?;
        created_stash = true;
    }

    // Ensure a local "gitup" branch exists
    ensure_branch(&repo, "gitup")?;
    checkout_branch(&repo, "gitup")?;

    // Fetch updates from remote.
    repo
        .find_remote("gitup")
        .expect("Remote disappeared since we last checked.")
        // We already checked earlier. This could be a TOCTOU, but man, it's pretty tight.
        .fetch(&["gitup"], None, None)
        .context("Failed to fetch from gitup remote")?;

    if let Ok(fetch_head) = repo.find_reference("FETCH_HEAD") {
        let annotated = repo.reference_to_annotated_commit(&fetch_head)?;
        // NB: This seems to not work if it's init'd but it does exist in the bare repo already.
        // Need some way to check this...
        fast_forward_if_needed(&repo, "gitup", &annotated)?;
    }

    // Stage all changes.
    if created_stash {
        repo.stash_apply(0, None)?;
    }
    {
        let mut index = repo.index()?;
        index.add_all(["*"].iter(), IndexAddOption::DEFAULT, None)?;
        index.write()?;
    }

    // Commit if there are staged changes.
    commit_if_needed(&repo)?;

    // Push to remote.
    // NB: We only check the remote exists, not necessairily its the one we made in Init...
    let mut push_opts = PushOptions::new();
    repo
        .find_remote("gitup")
        .expect("Remote disappeared since we last checked.")
        .push(&["refs/heads/gitup:refs/heads/gitup"], Some(&mut push_opts))
        .context("Failed to push to gitup remote")?;
    println!("Pushing gitup branch...");

    // Ain't okay, I got no way to (Switchback)
    if let Some(branch) = original_branch {
        checkout_branch(&repo, &branch)?;
        println!("Switched back to {branch}");
    }

    if created_stash {
        repo.stash_apply(0, None)?;
        repo.stash_drop(0)?;
    }

    Ok(())
}

// MARK: LLM generated
fn ensure_branch(repo: &Repository, name: &str) -> Result<()> {
    if repo.find_branch(name, BranchType::Local).is_ok() {
        return Ok(());
    }

    let head = repo.head()?;
    let target = head.target().context("HEAD does not point to a commit")?;
    let commit = repo
        .find_commit(target)
        .context("Failed to locate commit for HEAD")?;
    repo.branch(name, &commit, false)
        .context("Failed to create gitup branch")?;

    println!("'gitup' branch didn't exist, created it.");
    Ok(())
}

fn checkout_branch(repo: &Repository, name: &str) -> Result<()> {
    let reference = repo
        .find_reference(&format!("refs/heads/{name}"))
        .context("Branch reference not found")?;
    let obj = reference
        .peel(ObjectType::Commit)
        .context("Failed to peel branch to commit")?;

    let mut checkout = CheckoutBuilder::new();
    checkout.safe();
    repo.checkout_tree(&obj, Some(&mut checkout))
        .context("Failed to checkout tree")?;
    repo.set_head(&format!("refs/heads/{name}"))
        .context("Failed to set HEAD")?;
    Ok(())
}

fn fast_forward_if_needed(
    repo: &Repository,
    branch: &str,
    annotated: &AnnotatedCommit,
) -> Result<()> {
    let analysis = repo.merge_analysis(&[annotated])?;
    if analysis.0.is_fast_forward() {
        let refname = format!("refs/heads/{branch}");
        let mut reference = repo
            .find_reference(&refname)
            .or_else(|_| repo.reference(&refname, annotated.id(), true, "creating ff ref"))?;
        reference.set_target(annotated.id(), "Fast-Forward")?;
        repo.set_head(&refname)?;
        repo.checkout_head(Some(CheckoutBuilder::default().force()))
            .context("Failed to checkout after fast-forward")?;
    }
    Ok(())
}

fn commit_if_needed(repo: &Repository) -> Result<()> {
    let mut index = repo.index()?;
    if index.is_empty() {
        println!("Didn't need to sync anything, looks up to date.");
        return Ok(());
    }

    let tree_oid = index.write_tree()?;
    let tree = repo.find_tree(tree_oid)?;
    let signature = repo.signature()?;

    let head = repo.head().ok();
    let parents: Vec<git2::Commit> = match head {
        Some(head_ref) if head_ref.is_branch() => {
            let oid = head_ref
                .target()
                .context("HEAD does not point to a commit")?;
            vec![repo.find_commit(oid)?]
        }
        _ => Vec::new(),
    };

    let host = gethostname::gethostname();
    let timestamp = Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    let message = format!("autosync {:?} {}", host, timestamp);

    let parent_refs: Vec<&git2::Commit> = parents.iter().collect();
    repo.commit(
        Some("HEAD"),
        &signature,
        &signature,
        &message,
        &tree,
        &parent_refs,
    )
    .context("Failed to create commit")?;

    Ok(())
}
// MARK: -

fn init_repository() -> Result<()> {
    // get repository name.
    let (repo, repo_name) = get_repo_details()?;

    let gitup_repo_path = data_root()?.join("gitup").join(repo_name);

    match Repository::open(&gitup_repo_path) {
        Ok(_) => println!("Sync repo exists"),
        Err(_) => {
            println!("Creating sync repo in {gitup_repo_path:?}");
            Repository::init_bare(&gitup_repo_path)?;
        }
    }

    // Check if repo has a remote called "gitup", if not create it.
    if repo.find_remote("gitup").is_err() {
        let remote_url = gitup_repo_path
            .to_str()
            .context("gitup repository path is not valid UTF-8")?;
        repo.remote("gitup", remote_url)
            .context("Failed to create gitup remote")?;
        println!("Created remote 'gitup' at {remote_url}");
    }

    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Init => init_repository()?,
        Commands::Sync => sync_repository()?,
    }

    println!("Done!");

    Ok(())
}
