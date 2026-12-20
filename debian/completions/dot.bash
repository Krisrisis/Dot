if command -v dot >/dev/null 2>&1; then
    source <(COMPLETE=bash dot)
    compopt -o filenames dot
fi
