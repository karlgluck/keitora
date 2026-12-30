# Dispatch: the board fails on a task DB from an older build

Tracker task 3: the board shows `Invalid column name: source` for some projects
(reported as "this seems to happen for empty boards?").

## What is known

- Every task read is `SELECT * FROM tasks` mapped by `row_to_task`
  (`crates/keitora-tasks/src/lib.rs`), which reads the `source` column by name.
- The board reads through a read-only open, which runs no schema init, so a task DB
  made by an older build has no `source` column until something writes to it. The app
  migrates a DB on its first write, so a project nobody has written to since the
  upgrade (an "empty board") still fails on every read.

## What to do

1. Make a task read from a DB without the `source` column succeed, with the task read
   as an ordinary one. Do not migrate on a read-only open.
2. Add a test that reads tasks through the read-only open from a DB whose `tasks`
   table has no `source` column.
3. Run the `keitora-tasks` tests and workspace clippy.

## How to report

Commit on this branch, push it and open a pull request. Say in the session what was
changed and what was checked. Do not change the tracker task: the person who asked
closes it.
