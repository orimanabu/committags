#!/usr/bin/env bash
# Compare all records after replacing GNU Global's database-local file IDs.
set -euo pipefail
shopt -s inherit_errexit
export LC_ALL=C
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

digest() {
    local db=$1 file=$2
    gtags -d "$db/GPATH" > "$tmp/paths"
    if [[ $file == GPATH ]]; then
        awk -F '\t' '/^\.\// {print $1}' "$tmp/paths" | sort | sha256sum
        return
    fi
    gtags -d "$db/$file" |
        awk 'NR==FNR {
            if (/^[0-9]+\t/) paths[$1]=substr($0,index($0,"\t")+1)
            next
        }
        /^ __\./ {next}
        {
            if (!($2 in paths)) exit 1
            print $1 "\t" paths[$2] substr($0,index($0,"\t")+1+length($2))
        }' "$tmp/paths" - |
        sort --parallel=2 -S 256M | sha256sum
}

for file in GPATH GTAGS GRTAGS; do
    left=$(digest "$1" "$file")
    right=$(digest "$2" "$file")
    echo "$file $left $right"
    [[ $left == "$right" ]]
done
