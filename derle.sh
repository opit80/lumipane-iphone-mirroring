#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
export PATH="$HOME/.cargo/bin:$PATH"

usage() {
    cat <<'HELP'
Kullanım: ./derle.sh [--calistir [uygulama argümanları] | --kur | --kaldir]
  (seçeneksiz)  Yalnız app paketini release derler.
  --calistir    Release derler ve çalıştırır; kalan argümanları uygulamaya verir.
  --kur         Release derler, kullanıcı düzeyine kurar (sudo kullanmayın).
  --kaldir      Manifestteki değişmemiş dosyaları kaldırır; verileri korur.
  --help, -h    Bu yardımı gösterir.
LUMIPANE_PREFIX kurulum öneki (varsayılan: ~/.local).
LUMIPANE_OFFLINE=1 Cargo'nun ağı kullanmasını engeller (varsayılan: 0).
CARGO_TARGET_DIR derleme dizini (varsayılan: target).
LUMIPANE_BINARY yalnız --kur için hazır release ikilisi; verilirse derleme atlanır.
Eksik sistem paketleri yalnız bildirilir; otomatik kurulmaz.
HELP
}

die() { printf 'Hata: %s\n' "$*" >&2; exit 1; }
warn() { printf 'Bilgi: %s\n' "$*" >&2; }

action="${1:-}"
case "$action" in
    --calistir) shift ;;
    ''|--kur|--kaldir)
        if (( $# > 1 )); then usage >&2; exit 2; fi ;;
    --help|-h)
        if (( $# > 1 )); then usage >&2; exit 2; fi
        usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
esac
[[ "$(uname -s)" == Linux ]] || die 'Bu betik Linux içindir; Windows için build.cmd kullanın.'
if [[ "$action" == --kur || "$action" == --kaldir ]]; then
    (( EUID != 0 )) || die 'Kullanıcı kurulumu için sudo/root kullanmayın.'
fi
case "${LUMIPANE_OFFLINE:-0}" in 0|1) ;; *) die 'LUMIPANE_OFFLINE yalnız 0 veya 1 olabilir.' ;; esac
if [[ -n "${LUMIPANE_BINARY:-}" && "$action" != --kur ]]; then
    die 'LUMIPANE_BINARY yalnız --kur ile kullanılabilir.'
fi

prefix="$(realpath -m -- "${LUMIPANE_PREFIX:-$HOME/.local}")"
[[ "$prefix" != / && "$prefix" != *$'\n'* && "$prefix" != *$'\r'* && "$prefix" != *$'\t'* ]] ||
    die 'Geçersiz LUMIPANE_PREFIX: kök dizin ve kontrol karakterleri kullanılamaz.'
icons="$prefix/share/icons/hicolor"
manifest_rel=share/lumipane/install-manifest.tsv
manifest="$prefix/$manifest_rel"
sizes=(48 64 128 256)
files=(bin/lumipane share/applications/Lumipane.desktop)
for size in "${sizes[@]}"; do files+=("share/icons/hicolor/${size}x${size}/apps/Lumipane.png"); done

authorized_path() {
    local candidate
    for candidate in "${files[@]}"; do [[ "$1" != "$candidate" ]] || return 0; done
    return 1
}

# Do not follow a redirected parent directory or a final symlink during removal.
safe_path() {
    [[ "$(realpath -m -- "$prefix/$1")" == "$prefix/$1" && ! -L "$prefix/$1" ]] ||
        die "Kurulum yolu sembolik bağla yönlendirilmiş: $prefix/$1"
}

declare -A owned=()
read_manifest() {
    local digest relative extra
    safe_path "$manifest_rel"
    [[ ! -e "$manifest" || -f "$manifest" ]] || die 'Manifest normal bir dosya değil.'
    [[ -f "$manifest" ]] || return 0
    while IFS=$'\t' read -r digest relative extra || [[ -n "$digest$relative$extra" ]]; do
        [[ "$digest" =~ ^[a-f0-9]{64}(,[a-f0-9]{64})?$ && -n "$relative" && -z "$extra" ]] &&
            authorized_path "$relative" || die 'Geçersiz kurulum manifesti; hiçbir dosya silinmedi.'
        [[ ! -v 'owned[$relative]' ]] || die 'Manifestte yinelenen dosya var.'
        owned["$relative"]="$digest"
    done < "$manifest"
    # Validate all paths before changing anything.
    for relative in "${!owned[@]}"; do safe_path "$relative"; done
}

file_digest() {
    local result
    result="$(sha256sum < "$1")"
    printf '%s' "${result%% *}"
}

matches_owned() {
    local digest
    [[ -f "$prefix/$1" ]] || return 1
    digest="$(file_digest "$prefix/$1")"
    [[ ",${owned[$1]}," == *",$digest,"* ]]
}

refresh_caches() {
    if [[ -d "$prefix/share/applications" ]] && command -v update-desktop-database >/dev/null; then
        update-desktop-database "$prefix/share/applications" || warn 'Masaüstü veritabanı yenilenemedi.'
    fi
    if [[ -d "$icons" ]] && command -v gtk-update-icon-cache >/dev/null; then
        gtk-update-icon-cache -f -t "$icons" || warn 'Simge önbelleği yenilenemedi.'
    fi
}

package_help() {
    local ID='' ID_LIKE=''
    if [[ -r /etc/os-release ]]; then
        # shellcheck source=/dev/null
        . /etc/os-release
    fi
    case " $ID $ID_LIKE " in
        *arch*|*cachyos*)
            warn 'Arch/CachyOS paketleri (elle): pacman -S --needed base-devel rust clang pkgconf ffmpeg vulkan-icd-loader alsa-lib usbmuxd libx11 libxrandr libxi libxcursor libxkbcommon libxkbcommon-x11'
            warn 'Rustup kullanıyorsanız rust yerine rustup + kurulu stable toolchain; PipeWire için isteğe bağlı pipewire-alsa.' ;;
        *debian*|*ubuntu*)
            warn 'Debian/Ubuntu paketleri (elle): apt install build-essential cargo rustc pkg-config libclang-dev libavcodec-dev libavutil-dev libasound2-dev libvulkan1 usbmuxd libx11-6 libxrandr2 libxi6 libxcursor1 libxkbcommon0 libxkbcommon-x11-0'
            warn 'Dağıtımın FFmpeg geliştirme paketleri en az 9.0 olmalı; eski sürüm yeterli değildir. PipeWire için isteğe bağlı pipewire-alsa.' ;;
        *fedora*|*rhel*)
            warn 'Fedora paketleri (elle): dnf install gcc gcc-c++ cargo rust pkgconf-pkg-config clang-devel ffmpeg-free-devel alsa-lib-devel vulkan-loader usbmuxd libX11 libXrandr libXi libXcursor libxkbcommon libxkbcommon-x11'
            warn 'FFmpeg geliştirme paketleri en az 9.0 olmalı; tam codec desteği kullanılan depoya bağlıdır. PipeWire için isteğe bağlı pipewire-alsa.' ;;
        *) warn 'Gerekli paketler: C/C++ derleyici, Rust/Cargo, pkg-config, libclang, FFmpeg >=9.0 geliştirme dosyaları, ALSA geliştirme dosyaları, Vulkan loader, X11/XKB ve USB için usbmuxd.' ;;
    esac
    warn 'Bir Vulkan GPU sürücüsü, sistem yazı tipleri ve Wayland oturumunda XWayland da gerekir.'
}

usbmuxd_available() {
    command -v usbmuxd >/dev/null || [[ -x /usr/sbin/usbmuxd || -x /sbin/usbmuxd ]]
}

usb_help() {
    local rule found=0
    if ! usbmuxd_available; then
        warn 'usbmuxd yok: USB bağlantısı çalışmaz; Wi-Fi kullanılabilir. Dağıtımın usbmuxd paketini elle kurun.'
    fi
    # An /etc override (including /dev/null) takes precedence over vendor rules.
    local -A seen_rules=()
    for rule in /etc/udev/rules.d/*.rules /run/udev/rules.d/*.rules /usr/local/lib/udev/rules.d/*.rules /usr/lib/udev/rules.d/*.rules /lib/udev/rules.d/*.rules; do
        [[ -e "$rule" || -L "$rule" ]] || continue
        [[ ! -v 'seen_rules[${rule##*/}]' ]] || continue
        seen_rules["${rule##*/}"]=1
        if [[ -r "$rule" ]] && grep -Eq '^[[:space:]]*[^#[:space:]].*(SYSTEMD_WANTS.*usbmuxd|RUN.*usbmuxd)' "$rule"; then found=1; break; fi
    done
    if (( found == 0 )); then
        warn 'Etkin bir usbmuxd udev başlatma kuralı bulunamadı. packaging/linux/USB.md dosyasındaki sistem/udev notunu inceleyin.'
    fi
    warn 'usbmuxd.service için "static" normaldir: çoğu sistemde telefon takılınca udev başlatır; enable gerekmez. Tanılama: systemctl status usbmuxd; journalctl -u usbmuxd'
}

have_library() {
    local cache=''
    if command -v ldconfig >/dev/null; then cache="$(ldconfig -p 2>/dev/null || true)";
    elif [[ -x /sbin/ldconfig ]]; then cache="$(/sbin/ldconfig -p 2>/dev/null || true)"; fi
    [[ "$cache" == *"$1"* ]] || compgen -G "/usr/lib*/$1*" >/dev/null ||
        compgen -G "/usr/lib/*-linux-gnu/$1*" >/dev/null
}

preflight() {
    local tool candidate missing=0
    for tool in cargo rustc cc pkg-config; do
        if ! command -v "$tool" >/dev/null; then warn "Eksik derleme aracı: $tool"; missing=1; fi
    done
    if command -v cargo >/dev/null && ! cargo --offline --version >/dev/null 2>&1; then
        warn 'Cargo çalışmıyor; rustup kullanıyorsanız kurulu toolchain durumunu rustup show ile kontrol edin.'; missing=1
    fi
    if command -v rustc >/dev/null && ! rustc --version >/dev/null 2>&1; then
        warn 'Rust derleyicisi çalışmıyor; rustup kullanıyorsanız kurulu stable toolchain gerekir.'; missing=1
    fi
    if command -v pkg-config >/dev/null; then
        if ! pkg-config --exists 'libavcodec >= 63' 'libavutil >= 61'; then
            warn 'FFmpeg >=9.0 geliştirme dosyaları gerekli (libavcodec >=63, libavutil >=61, pkg-config).'; missing=1
        fi
        if ! pkg-config --exists alsa; then warn 'ALSA geliştirme dosyaları eksik (pkg-config: alsa).'; missing=1; fi
    fi
    if [[ -z "${LIBCLANG_PATH:-}" ]]; then
        for candidate in /usr/lib /usr/lib64 /usr/lib/llvm-*/lib /usr/lib/llvm*/lib /usr/local/lib; do
            if compgen -G "$candidate/libclang.so*" >/dev/null; then export LIBCLANG_PATH="$candidate"; break; fi
        done
    fi
    if [[ -z "${LIBCLANG_PATH:-}" ]] ||
        { [[ ! -f "$LIBCLANG_PATH" ]] && ! compgen -G "$LIBCLANG_PATH/libclang.so*" >/dev/null; }; then
        warn 'libclang bulunamadı; libclang/clang geliştirme paketini kurun veya LIBCLANG_PATH ayarlayın.'; missing=1
    fi
    if ! have_library libvulkan.so.1; then warn 'Vulkan loader eksik (libvulkan.so.1).'; missing=1; fi
    if (( missing )); then package_help; die 'Bağımlılık ön kontrolü başarısız; hiçbir sistem paketi kurulmadı.'; fi
    if ! usbmuxd_available; then warn 'USB için usbmuxd eksik (derleme ve Wi-Fi için zorunlu değil).'; package_help; fi
    export FFMPEG_DIR="${FFMPEG_DIR:-$(pkg-config --variable=prefix libavcodec)}"
}

if [[ "$action" == --kur || "$action" == --kaldir ]]; then read_manifest; fi
if [[ "$action" == --kaldir ]]; then
    if [[ ! -f "$manifest" ]]; then
        warn "Kurulum manifesti yok: $manifest; hiçbir dosya silinmedi."
        exit 0
    fi
    stage="$(mktemp -d)"
    pending=''
    trap 'rm -rf -- "$stage"; if [[ -n "$pending" ]]; then rm -f -- "$pending"; fi' EXIT
    : > "$stage/remaining"
    for relative in "${!owned[@]}"; do
        destination="$prefix/$relative"
        [[ -e "$destination" ]] || continue
        if matches_owned "$relative"; then
            rm -- "$destination"
        else
            warn "Değiştirilmiş dosya korundu: $destination"
            printf '%s\t%s\n' "${owned[$relative]}" "$relative" >> "$stage/remaining"
        fi
    done
    if [[ -s "$stage/remaining" ]]; then
        pending="$(mktemp "${manifest%/*}/.manifest.XXXXXX")"
        install -m644 -- "$stage/remaining" "$pending"
        mv -fT -- "$pending" "$manifest"
        pending=''
    else
        rm -- "$manifest"
        rmdir -- "$prefix/share/lumipane" 2>/dev/null || true
    fi
    refresh_caches
    printf 'Kaldırma tamamlandı: %s (değiştirilmiş dosyalar ve kullanıcı verileri korundu).\n' "$prefix"
    exit 0
fi

check_install_paths() {
    local relative destination
    for relative in "${files[@]}"; do
        safe_path "$relative"
        destination="$prefix/$relative"
        if [[ -e "$destination" ]]; then
            [[ -f "$destination" && -v 'owned[$relative]' ]] || die "Manifest dışı dosyanın üzerine yazılmadı: $destination"
            matches_owned "$relative" || die "Değiştirilmiş dosyanın üzerine yazılmadı: $destination"
        fi
    done
}
# Refuse collisions before spending time building. Do not adopt legacy/untracked files.
if [[ "$action" == --kur ]]; then check_install_paths; fi
if [[ -n "${LUMIPANE_BINARY:-}" ]]; then
    binary="$(realpath -e -- "$LUMIPANE_BINARY")"
    [[ -f "$binary" && -x "$binary" ]] || die 'LUMIPANE_BINARY çalıştırılabilir normal bir dosya olmalı.'
    printf 'Hazır ikili kuruluyor (derleme atlandı): %s\n' "$binary"
else
    preflight
    build_args=(--release -p app)
    if [[ "${LUMIPANE_OFFLINE:-0}" == 1 ]]; then build_args+=(--offline); fi
    cargo build "${build_args[@]}"
    binary="${CARGO_TARGET_DIR:-target}/release/Lumipane"
fi
if [[ "$action" == --calistir ]]; then exec "$binary" "$@"; fi
if [[ "$action" != --kur ]]; then exit 0; fi

# Exec has Desktop Entry value escaping plus quoted command argument escaping.
exec_path="$prefix/bin/lumipane"
exec_path=${exec_path//\\/\\\\}
exec_path=${exec_path//\"/\\\"}
exec_path=${exec_path//\$/\\\$}
exec_path=${exec_path//\`/\\\`}
exec_path=${exec_path//%/%%}
exec_path=${exec_path//\\/\\\\}
stage="$(mktemp -d)"
pending=''
trap 'rm -rf -- "$stage"; if [[ -n "$pending" ]]; then rm -f -- "$pending"; fi' EXIT
install -Dm755 -- "$binary" "$stage/bin/lumipane"
install -d -- "$stage/share/applications"
while IFS= read -r line; do
    if [[ "$line" == Exec=* ]]; then printf 'Exec=/usr/bin/env "%s"\n' "$exec_path";
    else printf '%s\n' "$line"; fi
done < packaging/linux/Lumipane.desktop > "$stage/share/applications/Lumipane.desktop"
for size in "${sizes[@]}"; do
    install -Dm644 -- "packaging/linux/icons/${size}x${size}/apps/Lumipane.png" \
        "$stage/share/icons/hicolor/${size}x${size}/apps/Lumipane.png"
done
if command -v desktop-file-validate >/dev/null; then
    desktop-file-validate "$stage/share/applications/Lumipane.desktop"
fi
# Building can take minutes: check again before replacing installed files.
safe_path "$manifest_rel"
check_install_paths
: > "$stage/manifest"
: > "$stage/intent"
for relative in "${files[@]}"; do
    digest="$(file_digest "$stage/$relative")"
    printf '%s\t%s\n' "$digest" "$relative" >> "$stage/manifest"
    # Keep the current hash as well until every replacement has completed.
    # This permits removal/retry after an interrupted upgrade or initial install.
    if [[ -f "$prefix/$relative" ]]; then
        previous="$(file_digest "$prefix/$relative")"
        if [[ "$previous" != "$digest" ]]; then digest+=",$previous"; fi
    fi
    printf '%s\t%s\n' "$digest" "$relative" >> "$stage/intent"
done
install -d -- "${manifest%/*}"
pending="$(mktemp "${manifest%/*}/.manifest.XXXXXX")"
install -m644 -- "$stage/intent" "$pending"
mv -fT -- "$pending" "$manifest"
pending=''
for relative in "${files[@]}"; do
    destination="$prefix/$relative"
    install -d -- "${destination%/*}"
    pending="$(mktemp "${destination%/*}/.lumipane.XXXXXX")"
    if [[ "$relative" == bin/lumipane ]]; then mode=755; else mode=644; fi
    install -m"$mode" -- "$stage/$relative" "$pending"
    mv -fT -- "$pending" "$destination"
    pending=''
done
pending="$(mktemp "${manifest%/*}/.manifest.XXXXXX")"
install -m644 -- "$stage/manifest" "$pending"
mv -fT -- "$pending" "$manifest"
pending=''
refresh_caches
printf 'Lumipane kuruldu: %s/bin/lumipane\n' "$prefix"
usb_help
