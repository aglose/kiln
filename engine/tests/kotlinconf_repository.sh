#!/usr/bin/env bash
# A Git repository with the pinned KotlinConf app, built by Tandoor alone. The same commit on every machine.
#   kotlinconf_repository.sh NEW_FOLDER          needs tandoor and an Android SDK with platform 37.2
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
dest=$1
source=$(mktemp -d)
trap 'rm -rf "$source"' EXIT
revision=$(cd "$here" && python3 -B -c 'from kotlinconf_core import REVISION; print(REVISION)')
git -C "$source" init --quiet
git -C "$source" fetch --quiet --depth=1 https://github.com/JetBrains/kotlinconf-app "$revision"
git -C "$source" checkout --quiet --detach FETCH_HEAD
python3 -B "$here/kotlinconf_migrate.py" "$source" "$dest"
cd "$dest"
tandoor lock :app:androidApp --variant debug
tandoor lock :app:androidApp --variant release
rm -rf .tandoor
git init --quiet
echo .tandoor > .gitignore
git add .
export GIT_AUTHOR_DATE='2026-01-01T00:00:00Z' GIT_COMMITTER_DATE='2026-01-01T00:00:00Z'
git -c user.name=ci -c user.email=ci@example.org -c commit.gpgsign=false commit --quiet -m "KotlinConf $revision with Tandoor"
echo "KotlinConf $revision, repository at $(git rev-parse HEAD), $(find . -name '*.kt' -not -path './.git/*' | wc -l) Kotlin files"
