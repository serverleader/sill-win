#!/usr/bin/env bash
set -euo pipefail
export SOURCE_DATE_EPOCH=0
cd "$(dirname "$0")/.."
ZIG="$(mise where zig@0.16.0)/zig"
WRAP="$PWD/target/zig-wrap"
mkdir -p "$WRAP"
cat > "$WRAP/win-zigcc" <<EOF
#!/usr/bin/env bash
args=()
for a in "\$@"; do
  case "\$a" in
    --target=*|-lmsvcrt|-lgcc_eh|-lgcc_s|-lgcc|--disable-auto-image-base|-Wl,--disable-auto-image-base|--dynamicbase|--high-entropy-va|--nxcompat) ;;
    *) args+=("\$a") ;;
  esac
done
exec "$ZIG" cc -target x86_64-windows-gnu "\${args[@]}"
EOF
printf '#!/usr/bin/env bash\nexec "%s" ar "$@"\n' "$ZIG" > "$WRAP/win-zigar"
printf '#!/usr/bin/env bash\nexec "%s" dlltool -m i386:x86-64 "$@"\n' "$ZIG" > "$WRAP/x86_64-w64-mingw32-dlltool"
printf '#!/usr/bin/env bash\nexec "%s" rc "$@"\n' "$ZIG" > "$WRAP/win-zigrc"
chmod +x "$WRAP/win-zigcc" "$WRAP/win-zigar" "$WRAP/x86_64-w64-mingw32-dlltool" "$WRAP/win-zigrc"
export CC_x86_64_pc_windows_gnullvm="$WRAP/win-zigcc" AR_x86_64_pc_windows_gnullvm="$WRAP/win-zigar"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER="$WRAP/win-zigcc"
export PATH="$WRAP:$PATH"
action="${1:-check}"
if (( $# )); then shift; fi
exec cargo "$action" --release --target x86_64-pc-windows-gnullvm -p panespan-host "$@"
