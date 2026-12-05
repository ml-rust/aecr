#!/usr/bin/env bash
set -euo pipefail

if [[ $# -lt 2 ]]; then
    echo "usage: $0 <base_dir> <new_dir>" >&2
    exit 1
fi

base_dir="$1"
new_dir="$2"

list_pngs() {
    local dir="$1"
    if [[ -d "$dir" ]]; then
        (cd "$dir" && find . -type f -name '*.png' -printf '%P\n' | sort)
    fi
}

sha256_of() {
    sha256sum "$1" | awk '{print $1}'
}

all_files="$(
    {
        list_pngs "$base_dir"
        list_pngs "$new_dir"
    } | sort -u
)"

added=0
changed=0
removed=0
unchanged=0
rows=""

while IFS= read -r rel; do
    [[ -z "$rel" ]] && continue
    base_file="$base_dir/$rel"
    new_file="$new_dir/$rel"

    if [[ ! -f "$base_file" && -f "$new_file" ]]; then
        added=$((added + 1))
        size="$(stat -c%s "$new_file")"
        rows+="| \`$rel\` | added | — | ${size} B |"$'\n'
    elif [[ -f "$base_file" && ! -f "$new_file" ]]; then
        removed=$((removed + 1))
        size="$(stat -c%s "$base_file")"
        rows+="| \`$rel\` | removed | ${size} B | — |"$'\n'
    else
        base_hash="$(sha256_of "$base_file")"
        new_hash="$(sha256_of "$new_file")"
        base_size="$(stat -c%s "$base_file")"
        new_size="$(stat -c%s "$new_file")"
        if [[ "$base_hash" == "$new_hash" ]]; then
            unchanged=$((unchanged + 1))
            rows+="| \`$rel\` | unchanged | ${base_size} B | ${new_size} B |"$'\n'
        else
            changed=$((changed + 1))
            rows+="| \`$rel\` | changed | ${base_size} B | ${new_size} B |"$'\n'
        fi
    fi
done <<< "$all_files"

echo "### AECR Studio Screenshots Diff"
echo ""
echo "- Added: **${added}**"
echo "- Changed: **${changed}**"
echo "- Removed: **${removed}**"
echo "- Unchanged: **${unchanged}**"
echo ""
echo "| Screen | Status | Base | New |"
echo "| --- | --- | ---: | ---: |"
printf '%s' "$rows"
