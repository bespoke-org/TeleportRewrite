# Sourced from the workspace root by `just version` and the macOS build.
package_id=$(cargo pkgid --locked -p tp-daemon)
# Cargo prints either #version or #name@version for a path package.
version=${package_id##*[@#]}
printf '%s\n' "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || {
    echo "Expected a numeric major.minor.patch version, got $version" >&2
    exit 1
}

channel=development
commit=unknown
build_number=${BUILD_NUMBER:-1}
full_history=false
if [ -e .git ] && git rev-parse --verify HEAD >/dev/null 2>&1; then
    commit=$(git rev-parse --short=8 HEAD)
    if [ "$(git rev-parse --is-shallow-repository)" = false ]; then
        full_history=true
        build_number=${BUILD_NUMBER:-$(git rev-list --count HEAD)}
    fi
fi
case "$build_number" in
    0*|*[!0-9]*) echo 'BUILD_NUMBER must be a positive integer without leading zeros.' >&2; exit 1 ;;
esac

# A checkout at a tag is still a development build unless explicitly requested.
if [ -n "${RELEASE_TAG:-}" ]; then
    if [ "$RELEASE_TAG" != "v$version" ] || [ "${version##*.}" != 0 ]; then
        echo "Release tag must match v$version and have patch zero." >&2
        exit 1
    fi
    if [ "$full_history" != true ] || [ -n "${BUILD_NUMBER:-}" ]; then
        echo 'Release builds require full Git history and no BUILD_NUMBER override.' >&2
        exit 1
    fi
    tagged=$(git rev-parse --verify "refs/tags/$RELEASE_TAG^{commit}")
    changes=$(git status --porcelain --untracked-files=normal)
    if [ "$tagged" != "$(git rev-parse HEAD)" ] || [ -n "$changes" ]; then
        echo "Release builds require a clean checkout of $RELEASE_TAG." >&2
        exit 1
    fi
    channel=release
fi
