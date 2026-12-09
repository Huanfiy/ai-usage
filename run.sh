#!/usr/bin/env bash
# 本机开发与构建入口。任意目录执行均可。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT"

MUSL_TARGET="x86_64-unknown-linux-musl"
PRICING_SNAPSHOT="crates/dash/pricing/litellm-snapshot.json"
DEFAULT_RELEASE_REPO="Huanfiy/ai-usage"
AGENT_SERVICE="ai-usage-agent.service"
DASH_SERVICE="ai-usage-dash.service"
REMOTE_DASH_BIND="127.0.0.1:3847"
PRICING_UPSTREAM_URLS=(
  "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json"
  "https://cdn.jsdelivr.net/gh/BerriAI/litellm@main/model_prices_and_context_window.json"
)
DEV_DASH_PORT=13847
DEV_PANEL_PORT=13848
DEV_UI_PORT=15173
DEV_PIDS=()
DEV_DIR=""
DEPLOY_TMP_DIR=""
RELEASE_BUNDLE_DIR=""
RELEASE_EXPECTED_VER=""

log() { printf '==> %s\n' "$*"; }
err() { printf 'run.sh: %s\n' "$*" >&2; }
die() { err "$*"; exit 1; }
need_cmd() { command -v "$1" >/dev/null 2>&1 || die "未找到命令: $1"; }
port_open() { (echo >/dev/tcp/"$1"/"$2") >/dev/null 2>&1; }

usage() {
  cat <<'EOF'
用法: ./run.sh <命令> [参数]

命令:
  build [release|musl]    构建 Web UI 与两端二进制（默认 debug；musl 为静态发布）
  deploy <target> [...]   部署/升级服务（默认从 GitHub Release 拉取 musl 包；配置走环境变量）
                            dash    [--release [tag] | --local]  升级远端看板并校验 /v1/health
                            local   [--release [tag] | --local]  更新本机二进制并重启已启用服务
                            pricing [json-file]                  导入价目表到远端看板（热生效）
  dev [agent|dash] [--ui] [--no-join]
                          即用即清的隔离开发环境（默认 dash + agent 一对并自动配对；
                          不碰 3847/3848 主服务与本机配置，退出自动清理临时目录）
  test [...]              cargo test --workspace；其余参数原样转发
  agent [release] [...]   转发给 ai-usage-agent；agent reload 重编并重启 user service
  dash  [release] [...]   转发给 ai-usage-dash
  clean [all]             清理构建产物；all 含 node_modules

deploy 环境变量（运行环境配置，不写入仓库）:
  AI_USAGE_DASH_HOST      远端看板 SSH 目标，deploy dash / pricing 必填（如 user@example.com）
  AI_USAGE_DASH_URL       远端看板公开地址，可选（如 https://usage.example.com），用于公网冒烟检查

示例:
  ./run.sh dev            # 隔离的看板 + 采集端一对（自动配对并首轮同步）
  ./run.sh dev --ui       # 同上，额外挂上 Vite 前端热更新
  ./run.sh dev agent      # 只起隔离采集端面板
  ./run.sh dev dash --ui  # 只起隔离看板 + Vite 热更新
  ./run.sh build
  ./run.sh deploy dash            # 从最新 GitHub Release 升级远端看板
  ./run.sh deploy dash v0.8.0     # 从指定 Release tag 升级远端看板
  ./run.sh deploy dash --local    # 使用本地 musl 构建升级远端看板
  ./run.sh deploy local           # 从最新 GitHub Release 升级本机服务
  ./run.sh deploy pricing         # 拉取最新价目表并热导入远端看板
  ./run.sh agent reload   # 编采集端、装到 user service 路径并重启
  ./run.sh test
EOF
}

bin_path() {
  local name="$1" profile="$2"
  case "$profile" in
    musl) printf '%s/target/%s/release/%s' "$ROOT" "$MUSL_TARGET" "$name" ;;
    release) printf '%s/target/release/%s' "$ROOT" "$name" ;;
    *) printf '%s/target/debug/%s' "$ROOT" "$name" ;;
  esac
}

take_profile() {
  PROFILE=debug
  if [[ "${1:-}" == "release" || "${1:-}" == "--release" ]]; then
    PROFILE=release
    shift
  fi
  REST=("$@")
}

web_install() {
  need_cmd npm
  if [[ ! -d "$ROOT/web/node_modules" ]]; then
    log "安装 Web 依赖"
    (cd "$ROOT/web" && npm ci)
  fi
}

web_build() {
  web_install
  log "构建 Web UI"
  (cd "$ROOT/web" && npm run build)
}

cargo_bins() {
  local profile="$1"
  shift
  need_cmd cargo
  local args=() p
  if [[ "$profile" == musl ]]; then
    need_cmd rustup
    need_cmd musl-gcc
    rustup target list --installed | grep -qx "$MUSL_TARGET" \
      || die "未安装 musl target。先执行: rustup target add $MUSL_TARGET"
    export CC_x86_64_unknown_linux_musl=musl-gcc
    export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=musl-gcc
    export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }-C target-feature=+crt-static"
    args+=(--release --target "$MUSL_TARGET")
  elif [[ "$profile" == release ]]; then
    args+=(--release)
  fi
  for p in "$@"; do
    args+=(-p "$p")
  done
  log "cargo build ${args[*]}"
  cargo build "${args[@]}"
}

assert_static() {
  local bin="$1" info ldd_out
  [[ -x "$bin" ]] || die "未找到二进制: $bin"
  info="$(file -b "$bin" 2>/dev/null || file "$bin")"
  log "$bin: $info"
  command -v ldd >/dev/null 2>&1 || return 0
  ldd_out="$(ldd "$bin" 2>&1 || true)"
  grep -qiE 'not a dynamic executable|statically linked' <<<"$ldd_out" && return 0
  err "$ldd_out"
  die "不是静态二进制: $bin"
}

pick_port() {
  local p="$1" skip="${2:-}"
  while port_open 127.0.0.1 "$p" || [[ "$p" == "$skip" ]]; do
    p=$((p + 1))
  done
  printf '%s\n' "$p"
}

wait_port() {
  local host="$1" port="$2" pid="${3:-}" i
  for i in $(seq 1 80); do
    if [[ -n "$pid" ]] && ! kill -0 "$pid" 2>/dev/null; then
      return 1
    fi
    port_open "$host" "$port" && return 0
    sleep 0.1
  done
  return 1
}

cleanup_dev() {
  local pid
  trap - EXIT INT TERM
  for pid in "${DEV_PIDS[@]}"; do
    kill "$pid" 2>/dev/null || true
  done
  for pid in "${DEV_PIDS[@]}"; do
    wait "$pid" 2>/dev/null || true
  done
  if [[ -n "$DEV_DIR" && -d "$DEV_DIR" ]]; then
    rm -rf "$DEV_DIR"
  fi
}

approve_dev_join() {
  local dash_port="$1" base="http://127.0.0.1:${dash_port}" body="" join_id="" i
  for i in $(seq 1 50); do
    body="$(curl -fsS "${base}/v1/joins" 2>/dev/null || true)"
    join_id="$(grep -oE '"join_id":"[^"]+"' <<<"$body" | head -n1 | cut -d'"' -f4 || true)"
    if [[ -n "$join_id" ]]; then
      curl -fsS -X POST "${base}/v1/joins/${join_id}/approve" >/dev/null
      return 0
    fi
    sleep 0.1
  done
  return 1
}

cmd_build() {
  local profile=debug
  case "${1:-}" in
    "") ;;
    release|--release) profile=release ;;
    musl) profile=musl ;;
    *) die "未知参数: $1（可用: release | musl）" ;;
  esac
  [[ $# -le 1 ]] || die "未知参数: $*（可用: release | musl）"
  # 发布构建前刷新内置价目快照（CI 直接使用入库快照）。
  if [[ "$profile" == musl && -z "${CI:-}" ]]; then
    if command -v python3 >/dev/null 2>&1 && python3 "$ROOT/scripts/update-pricing-snapshot.py"; then
      git -C "$ROOT" diff --quiet -- "$PRICING_SNAPSHOT" \
        || log "价目快照已更新，发版前记得提交 $PRICING_SNAPSHOT"
    else
      err "价目快照刷新失败，沿用仓库内现有快照"
    fi
  fi
  web_build
  cargo_bins "$profile" ai-usage-dash ai-usage-agent
  if [[ "$profile" == musl ]]; then
    assert_static "$(bin_path ai-usage-dash musl)"
    assert_static "$(bin_path ai-usage-agent musl)"
  fi
  log "完成 → $(bin_path ai-usage-dash "$profile")"
}

cmd_dev() {
  local mode="pair" with_ui=0 auto_join=1
  while [[ $# -gt 0 ]]; do
    case "$1" in
      agent|dash)
        [[ "$mode" == "pair" ]] || die "dev 只能指定一个目标: $1"
        mode="$1"
        ;;
      --ui) with_ui=1 ;;
      --no-join) auto_join=0 ;;
      -h|--help)
        usage
        return 0
        ;;
      *) die "未知 dev 参数: $1（可用: [agent|dash] [--ui] [--no-join]）" ;;
    esac
    shift
  done
  [[ "$mode" != "agent" || "$with_ui" -eq 0 ]] || die "dev agent 不支持 --ui"

  local bins=()
  [[ "$mode" == "agent" ]] || bins+=(ai-usage-dash)
  [[ "$mode" == "dash" ]] || bins+=(ai-usage-agent)
  if [[ "$mode" != "agent" && "$with_ui" -eq 0 && ! -f "$ROOT/web/dist/index.html" ]]; then
    web_build
  fi
  [[ "$with_ui" -eq 0 ]] || web_install
  if [[ "$mode" == "pair" && "$auto_join" -eq 1 ]]; then
    need_cmd curl
  fi
  cargo_bins debug "${bins[@]}"

  DEV_DIR="$(mktemp -d "${TMPDIR:-/tmp}/ai-usage-dev.XXXXXX")"
  trap cleanup_dev EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM

  local dash_port="" panel_port="" ui_port="" dash_pid="" ui_pid="" agent_pid=""
  if [[ "$mode" != "agent" ]]; then
    dash_port="$(pick_port "$DEV_DASH_PORT")"
    RUST_LOG="${RUST_LOG:-warn}" "$(bin_path ai-usage-dash debug)" \
      --config "$DEV_DIR/dash.toml" --data-dir "$DEV_DIR/dash-data" \
      serve --bind "127.0.0.1:${dash_port}" >"$DEV_DIR/dash.log" 2>&1 &
    dash_pid=$!
    DEV_PIDS+=("$dash_pid")
    if ! wait_port 127.0.0.1 "$dash_port" "$dash_pid"; then
      cat "$DEV_DIR/dash.log" >&2 || true
      die "沙箱看板启动失败"
    fi
  fi

  if [[ "$with_ui" -eq 1 ]]; then
    ui_port="$(pick_port "$DEV_UI_PORT")"
    (
      cd "$ROOT/web"
      VITE_API_URL="http://127.0.0.1:${dash_port}" \
        exec ./node_modules/.bin/vite --host 127.0.0.1 --port "$ui_port" --strictPort
    ) >"$DEV_DIR/vite.log" 2>&1 &
    ui_pid=$!
    DEV_PIDS+=("$ui_pid")
    if ! wait_port 127.0.0.1 "$ui_port" "$ui_pid"; then
      cat "$DEV_DIR/vite.log" >&2 || true
      die "Vite 启动失败"
    fi
  fi

  if [[ "$mode" != "dash" ]]; then
    panel_port="$(pick_port "$DEV_PANEL_PORT" "$dash_port")"
    {
      printf 'bind = "127.0.0.1:%s"\n' "$panel_port"
      if [[ "$mode" == "pair" ]]; then
        printf '\n[[destinations]]\nurl = "http://127.0.0.1:%s"\ntoken = ""\n' "$dash_port"
      fi
    } >"$DEV_DIR/agent.toml"
    "$(bin_path ai-usage-agent debug)" \
      --config "$DEV_DIR/agent.toml" --data-dir "$DEV_DIR/agent-data" \
      daemon >"$DEV_DIR/agent.log" 2>&1 &
    agent_pid=$!
    DEV_PIDS+=("$agent_pid")
    if ! wait_port 127.0.0.1 "$panel_port" "$agent_pid"; then
      cat "$DEV_DIR/agent.log" >&2 || true
      die "沙箱采集端启动失败"
    fi
  fi

  log "沙箱目录  ${DEV_DIR}（Ctrl+C 停止并自动清理，不影响主服务）"
  [[ -z "$ui_port" ]] || log "Vite UI   http://127.0.0.1:${ui_port}  → API http://127.0.0.1:${dash_port}"
  [[ -z "$dash_port" || -n "$ui_port" ]] || log "看板      http://127.0.0.1:${dash_port}"
  [[ -z "$panel_port" ]] || log "采集面板  http://127.0.0.1:${panel_port}"

  if [[ "$mode" == "pair" && "$auto_join" -eq 1 ]]; then
    if approve_dev_join "$dash_port"; then
      log "已自动完成配对，等待首次本机同步…"
    else
      err "自动配对超时，请在看板设置页手动批准"
    fi
  fi

  wait -n "${DEV_PIDS[@]}"
}

cleanup_deploy() {
  if [[ -n "$DEPLOY_TMP_DIR" && -d "$DEPLOY_TMP_DIR" ]]; then
    rm -rf "$DEPLOY_TMP_DIR"
  fi
}

install_bin_atomic() {
  local src="$1" dst="$2" dir tmp
  [[ -x "$src" ]] || die "未找到可执行文件: $src"
  dir="$(dirname "$dst")"
  mkdir -p "$dir"
  tmp="${dst}.new.$$"
  cp "$src" "$tmp"
  chmod 755 "$tmp"
  mv "$tmp" "$dst"
}

extract_bin_version() {
  local bin="$1" out
  out="$("$bin" --version 2>/dev/null || true)"
  awk '{print $2}' <<<"$out" | head -n1
}

assert_health_json() {
  local body="$1" expected_ver="${2:-}" expected_re
  grep -qE '"ok"[[:space:]]*:[[:space:]]*true' <<<"$body" \
    || die "健康检查未返回 ok:true: $body"
  if [[ -n "$expected_ver" ]]; then
    expected_re="${expected_ver//./\\.}"
    grep -qE "\"version\"[[:space:]]*:[[:space:]]*\"${expected_re}\"" <<<"$body" \
      || die "线上版本不匹配（期望 ${expected_ver}）: $body"
  fi
}

resolve_release_repo() {
  if [[ -n "${AI_USAGE_RELEASE_REPO:-}" ]]; then
    printf '%s\n' "$AI_USAGE_RELEASE_REPO"
    return 0
  fi
  local url repo=""
  url="$(git -C "$ROOT" remote get-url origin 2>/dev/null || true)"
  case "$url" in
    git@github.com:*)
      repo="${url#git@github.com:}"
      repo="${repo%.git}"
      ;;
    https://github.com/*|http://github.com/*)
      repo="${url#*github.com/}"
      repo="${repo%.git}"
      ;;
  esac
  printf '%s\n' "${repo:-$DEFAULT_RELEASE_REPO}"
}

resolve_latest_release_tag() {
  local repo="$1" tag=""
  if command -v gh >/dev/null 2>&1; then
    tag="$(gh release view --repo "$repo" --json tagName --jq .tagName 2>/dev/null || true)"
  fi
  if [[ -z "$tag" ]]; then
    need_cmd curl
    tag="$(curl -fsSL "https://api.github.com/repos/${repo}/releases/latest" \
      | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n1)"
  fi
  [[ -n "$tag" ]] || die "无法获取 ${repo} 最新 Release tag，请显式指定版本号或检查网络"
  printf '%s\n' "$tag"
}

fetch_release_bundle() {
  local req_tag="${1:-}" repo tag ver name tarball sha_out
  need_cmd tar
  need_cmd sha256sum
  repo="$(resolve_release_repo)"
  if [[ -n "$req_tag" ]]; then
    tag="v${req_tag#v}"
  else
    log "查询 ${repo} 最新 Release"
    tag="$(resolve_latest_release_tag "$repo")"
  fi
  ver="${tag#v}"
  name="ai-usage-${ver}-${MUSL_TARGET}"
  tarball="${name}.tar.gz"

  DEPLOY_TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/ai-usage-deploy.XXXXXX")"
  trap cleanup_deploy EXIT

  log "下载 ${repo} ${tag} (${tarball})"
  if command -v gh >/dev/null 2>&1; then
    gh release download "$tag" --repo "$repo" --dir "$DEPLOY_TMP_DIR" \
      --pattern "$tarball" --pattern "SHA256SUMS" --clobber
  else
    need_cmd curl
    local base="https://github.com/${repo}/releases/download/${tag}"
    curl -fsSL -o "${DEPLOY_TMP_DIR}/${tarball}" "${base}/${tarball}"
    curl -fsSL -o "${DEPLOY_TMP_DIR}/SHA256SUMS" "${base}/SHA256SUMS"
  fi

  sha_out="$(cd "$DEPLOY_TMP_DIR" && sha256sum -c SHA256SUMS --ignore-missing)"
  grep -qF "${tarball}: OK" <<<"$sha_out" || die "SHA256 校验失败: ${sha_out}"
  log "校验通过: ${sha_out}"

  tar -xzf "${DEPLOY_TMP_DIR}/${tarball}" -C "$DEPLOY_TMP_DIR"
  RELEASE_BUNDLE_DIR="${DEPLOY_TMP_DIR}/${name}"
  RELEASE_EXPECTED_VER="$ver"
  [[ -d "$RELEASE_BUNDLE_DIR" ]] || die "解压目录不存在: ${RELEASE_BUNDLE_DIR}"
}

parse_deploy_source() {
  DEPLOY_SOURCE="release"
  DEPLOY_TAG=""
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --release)
        DEPLOY_SOURCE="release"
        if [[ $# -ge 2 && "${2:-}" != -* ]]; then
          DEPLOY_TAG="$2"
          shift
        fi
        ;;
      --local)
        DEPLOY_SOURCE="local"
        ;;
      -h|--help)
        usage
        exit 0
        ;;
      -*)
        die "未知 deploy 参数: $1（可用: --release [tag] | --local）"
        ;;
      *)
        [[ -z "$DEPLOY_TAG" ]] || die "只能指定一个 Release tag: $1"
        DEPLOY_SOURCE="release"
        DEPLOY_TAG="$1"
        ;;
    esac
    shift
  done
  if [[ "$DEPLOY_SOURCE" == "local" && -n "$DEPLOY_TAG" ]]; then
    die "--local 不能与 Release tag 同时使用"
  fi
}

require_dash_host() {
  if [[ -z "${AI_USAGE_DASH_HOST:-}" ]]; then
    err "缺少环境变量: AI_USAGE_DASH_HOST（例如 export AI_USAGE_DASH_HOST='user@example.com'）"
    err "部署目标属于运行环境配置，不应写入仓库。"
    exit 1
  fi
  if [[ -n "${AI_USAGE_DASH_URL:-}" ]]; then
    case "$AI_USAGE_DASH_URL" in
      http://*|https://*) ;;
      *) die "AI_USAGE_DASH_URL 必须以 http:// 或 https:// 开头: $AI_USAGE_DASH_URL" ;;
    esac
  fi
}

user_service_is_enabled() {
  command -v systemctl >/dev/null 2>&1 \
    && systemctl --user is-enabled "$1" >/dev/null 2>&1
}

user_service_is_active() {
  command -v systemctl >/dev/null 2>&1 \
    && systemctl --user is-active "$1" >/dev/null 2>&1
}

cmd_deploy_dash() {
  parse_deploy_source "$@"
  require_dash_host
  need_cmd ssh
  need_cmd scp

  local src_bin expected_ver remote_tmp health_body dash_url=""

  if [[ "$DEPLOY_SOURCE" == "release" ]]; then
    fetch_release_bundle "$DEPLOY_TAG"
    src_bin="${RELEASE_BUNDLE_DIR}/ai-usage-dash"
    expected_ver="$RELEASE_EXPECTED_VER"
  else
    cmd_build musl
    src_bin="$(bin_path ai-usage-dash musl)"
    expected_ver="$(extract_bin_version "$src_bin")"
  fi
  [[ -x "$src_bin" ]] || die "未找到可执行文件: $src_bin"

  remote_tmp="/tmp/ai-usage-dash.deploy.$$"
  log "上传 ai-usage-dash (${expected_ver:-unknown}) → ${AI_USAGE_DASH_HOST}"
  scp "$src_bin" "${AI_USAGE_DASH_HOST}:${remote_tmp}"

  log "远端备份并重启 ${DASH_SERVICE}"
  ssh "$AI_USAGE_DASH_HOST" bash -s -- "$remote_tmp" "$DASH_SERVICE" <<'EOF'
set -euo pipefail
remote_tmp="$1"
svc="$2"
trap 'rm -f "$remote_tmp"' EXIT

bin="$HOME/.local/bin/ai-usage-dash"
data_dir="$HOME/.local/share/ai-usage/dash"
bak="$data_dir/backup-$(date +%Y%m%d-%H%M%S)"

sudo systemctl stop "$svc"
mkdir -p "$bak" "$(dirname "$bin")"
if [[ -f "$bin" ]]; then
  cp -a "$bin" "$bak/"
fi
for f in "$data_dir"/usage.sqlite*; do
  [[ -e "$f" ]] && cp -a "$f" "$bak/"
done

install -m 755 "$remote_tmp" "$bin"
if ! sudo systemctl start "$svc"; then
  echo "远端启动 ${svc} 失败，备份保留在 ${bak}" >&2
  journalctl -u "$svc" -n 30 --no-pager >&2 || true
  exit 1
fi
echo "已备份至 ${bak}"
EOF

  log "校验远端回环健康状态 (${REMOTE_DASH_BIND})"
  health_body="$(ssh "$AI_USAGE_DASH_HOST" bash -s -- "$REMOTE_DASH_BIND" <<'EOF'
set -euo pipefail
bind="$1"
for _ in $(seq 1 40); do
  if out="$(curl -fsS "http://${bind}/v1/health" 2>/dev/null)"; then
    printf '%s\n' "$out"
    exit 0
  fi
  sleep 0.25
done
exit 1
EOF
)" || die "远端回环 /v1/health 校验超时"
  assert_health_json "$health_body" "$expected_ver"
  log "远端回环健康: ${health_body}"

  if [[ -n "${AI_USAGE_DASH_URL:-}" ]]; then
    need_cmd curl
    dash_url="${AI_USAGE_DASH_URL%/}"
    log "校验公网健康状态 (${dash_url}/v1/health)"
    health_body="$(curl -fsS --retry 3 --retry-all-errors --connect-timeout 10 --max-time 20 "${dash_url}/v1/health")"
    assert_health_json "$health_body" "$expected_ver"
    log "公网健康: ${health_body}"
  fi

  log "远端看板部署完成 (${expected_ver:-unknown})"
}

cmd_deploy_local() {
  parse_deploy_source "$@"

  local dash_active=0 dash_enabled=0 agent_active=0 agent_enabled=0
  local update_dash=0 src_agent src_dash expected_ver=""
  local dst_agent="$HOME/.local/bin/ai-usage-agent"
  local dst_dash="$HOME/.local/bin/ai-usage-dash"

  user_service_is_active "$DASH_SERVICE" && dash_active=1
  user_service_is_enabled "$DASH_SERVICE" && dash_enabled=1
  user_service_is_active "$AGENT_SERVICE" && agent_active=1
  user_service_is_enabled "$AGENT_SERVICE" && agent_enabled=1

  if (( dash_active || dash_enabled )) || [[ -e "$dst_dash" ]]; then
    update_dash=1
  fi

  if [[ "$DEPLOY_SOURCE" == "release" ]]; then
    fetch_release_bundle "$DEPLOY_TAG"
    src_agent="${RELEASE_BUNDLE_DIR}/ai-usage-agent"
    src_dash="${RELEASE_BUNDLE_DIR}/ai-usage-dash"
    expected_ver="$RELEASE_EXPECTED_VER"
  else
    if (( update_dash )); then
      web_build
      cargo_bins release ai-usage-dash ai-usage-agent
      src_dash="$(bin_path ai-usage-dash release)"
    else
      cargo_bins release ai-usage-agent
    fi
    src_agent="$(bin_path ai-usage-agent release)"
    expected_ver="$(extract_bin_version "$src_agent")"
  fi

  if (( agent_active )); then
    log "停止本机 ${AGENT_SERVICE}"
    systemctl --user stop "$AGENT_SERVICE"
  fi
  if (( dash_active )); then
    log "停止本机 ${DASH_SERVICE}"
    systemctl --user stop "$DASH_SERVICE"
  fi

  if (( update_dash )); then
    install_bin_atomic "$src_dash" "$dst_dash"
    log "已安装 ${dst_dash} ($("$dst_dash" --version))"
  fi
  install_bin_atomic "$src_agent" "$dst_agent"
  log "已安装 ${dst_agent} ($("$dst_agent" --version))"

  # 按「先 dash 后 agent」顺序启动原本已启用或运行中的服务；不启动 disabled 的服务。
  if (( dash_active || dash_enabled )); then
    log "启动本机 ${DASH_SERVICE}"
    systemctl --user start "$DASH_SERVICE"
    local dash_cfg dash_bind dash_host dash_port health_body
    dash_cfg="${XDG_CONFIG_HOME:-$HOME/.config}/ai-usage/dash.toml"
    dash_bind="$(sed -n 's/^[[:space:]]*bind[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$dash_cfg" 2>/dev/null | head -n1)"
    dash_bind="${dash_bind:-127.0.0.1:3847}"
    dash_host="${dash_bind%:*}"
    dash_port="${dash_bind##*:}"
    wait_port "$dash_host" "$dash_port" || {
      err "${DASH_SERVICE} 已启动，但尚未监听 ${dash_bind}"
      systemctl --user --no-pager --full status "$DASH_SERVICE" >&2 || true
      exit 1
    }
    if command -v curl >/dev/null 2>&1; then
      health_body="$(curl -fsS "http://${dash_bind}/v1/health")"
      assert_health_json "$health_body" "$expected_ver"
      log "本机看板健康: ${health_body}"
    fi
  fi

  if (( agent_active || agent_enabled )); then
    log "启动本机 ${AGENT_SERVICE}"
    systemctl --user start "$AGENT_SERVICE"
    local cfg bind host port
    cfg="${XDG_CONFIG_HOME:-$HOME/.config}/ai-usage/agent.toml"
    bind="$(sed -n 's/^[[:space:]]*bind[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$cfg" 2>/dev/null | head -n1)"
    bind="${bind:-127.0.0.1:3848}"
    host="${bind%:*}"
    port="${bind##*:}"
    wait_port "$host" "$port" || {
      err "${AGENT_SERVICE} 已启动，但面板尚未监听 ${bind}"
      systemctl --user --no-pager --full status "$AGENT_SERVICE" >&2 || true
      exit 1
    }
    log "采集面板 http://${bind}"
  else
    log "本机未启用 ${AGENT_SERVICE}，仅更新了二进制"
  fi
}

cmd_deploy_pricing() {
  if [[ "${1:-}" == "-h" || "${1:-}" == "--help" ]]; then
    usage
    return 0
  fi
  [[ $# -le 1 ]] || die "deploy pricing 最多接受一个本地 JSON 文件路径"
  require_dash_host
  need_cmd ssh
  need_cmd scp

  local src_file="${1:-}" remote_tmp status_body
  if [[ -n "$src_file" ]]; then
    [[ -f "$src_file" ]] || die "价目文件不存在: $src_file"
  else
    need_cmd curl
    DEPLOY_TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/ai-usage-deploy.XXXXXX")"
    trap cleanup_deploy EXIT
    src_file="${DEPLOY_TMP_DIR}/litellm.json"
    local url downloaded=0
    for url in "${PRICING_UPSTREAM_URLS[@]}"; do
      log "下载价目表: ${url}"
      if curl -fsSL --connect-timeout 15 --max-time 60 -o "$src_file" "$url"; then
        downloaded=1
        break
      fi
      err "下载失败，尝试下一个源: ${url}"
    done
    (( downloaded )) || die "无法从上游拉取 LiteLLM 价目表"
  fi

  if command -v python3 >/dev/null 2>&1; then
    python3 -m json.tool "$src_file" >/dev/null || die "价目文件不是合法 JSON: $src_file"
  fi

  remote_tmp="/tmp/ai-usage-pricing.$$.json"
  log "上传价目表 → ${AI_USAGE_DASH_HOST}"
  scp "$src_file" "${AI_USAGE_DASH_HOST}:${remote_tmp}"

  log "热导入到远端看板 (${REMOTE_DASH_BIND})"
  status_body="$(ssh "$AI_USAGE_DASH_HOST" bash -s -- "$remote_tmp" "$REMOTE_DASH_BIND" <<'EOF'
set -euo pipefail
remote_tmp="$1"
bind="$2"
trap 'rm -f "$remote_tmp"' EXIT
curl -fsS -X POST -H "Content-Type: application/json" \
  --data-binary "@${remote_tmp}" "http://${bind}/v1/pricing/import" >/dev/null
curl -fsS "http://${bind}/v1/pricing"
EOF
)"
  log "远端价目状态: ${status_body}"
}

cmd_deploy() {
  local target="${1:-}"
  shift || true
  case "$target" in
    dash) cmd_deploy_dash "$@" ;;
    local) cmd_deploy_local "$@" ;;
    pricing) cmd_deploy_pricing "$@" ;;
    ""|-h|--help|help) usage ;;
    *) die "未知 deploy 目标: $target（可用: dash | local | pricing）" ;;
  esac
}

cmd_agent_reload() {
  local src dst dir tmp cfg bind host port
  cargo_bins "$PROFILE" ai-usage-agent
  src="$(bin_path ai-usage-agent "$PROFILE")"
  [[ -x "$src" ]] || die "未找到二进制: $src"
  dst="$(command -v systemctl >/dev/null 2>&1 && systemctl --user show -p ExecStart --value "$AGENT_SERVICE" 2>/dev/null | sed -n 's/.*path=\([^[:space:];]*\).*/\1/p' || true)"
  dst="${dst:-$HOME/.local/bin/ai-usage-agent}"
  [[ "$(basename "$dst")" == "ai-usage-agent" ]] || die "拒绝覆盖非采集端路径: $dst"

  dir="$(dirname "$dst")"
  mkdir -p "$dir"
  tmp="${dst}.new.$$"
  cp "$src" "$tmp"
  chmod 755 "$tmp"
  mv "$tmp" "$dst"
  log "已安装 $dst"

  if command -v systemctl >/dev/null 2>&1 && {
    systemctl --user is-enabled "$AGENT_SERVICE" >/dev/null 2>&1 \
      || systemctl --user is-active "$AGENT_SERVICE" >/dev/null 2>&1
  }; then
    log "重启 $AGENT_SERVICE"
    systemctl --user restart "$AGENT_SERVICE"
    cfg="${XDG_CONFIG_HOME:-$HOME/.config}/ai-usage/agent.toml"
    bind="$(sed -n 's/^[[:space:]]*bind[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$cfg" 2>/dev/null | head -n1)"
    bind="${bind:-127.0.0.1:3848}"
    host="${bind%:*}"
    port="${bind##*:}"
    wait_port "$host" "$port" || {
      err "service 已重启，但面板尚未监听 ${bind}"
      systemctl --user --no-pager --full status "$AGENT_SERVICE" >&2 || true
      exit 1
    }
    log "面板  http://${bind}"
  else
    log "未安装 user service。前台：./run.sh agent daemon ；安装：./run.sh agent daemon install"
  fi
}

cmd_agent() {
  take_profile "$@"
  local sub="${REST[0]:-}"
  if [[ "$sub" == "reload" ]]; then
    [[ ${#REST[@]} -le 1 ]] || die "未知参数: ${REST[*]:1}"
    cmd_agent_reload
    return
  fi
  cargo_bins "$PROFILE" ai-usage-agent
  exec "$(bin_path ai-usage-agent "$PROFILE")" "${REST[@]}"
}

cmd_dash() {
  take_profile "$@"
  cargo_bins "$PROFILE" ai-usage-dash
  exec "$(bin_path ai-usage-dash "$PROFILE")" "${REST[@]}"
}

cmd_clean() {
  case "${1:-}" in
    "") ;;
    all|--all) ;;
    *) die "未知参数: $1（可用: all）" ;;
  esac
  command -v cargo >/dev/null 2>&1 && { log "cargo clean"; cargo clean; }
  log "删除 web/dist crates/dash/web-dist"
  rm -rf "$ROOT/web/dist" "$ROOT/crates/dash/web-dist"
  if [[ "${1:-}" == all || "${1:-}" == --all ]]; then
    log "删除 web/node_modules"
    rm -rf "$ROOT/web/node_modules"
  fi
}

main() {
  local cmd="${1:-}"
  shift || true
  case "$cmd" in
    ""|-h|--help|help) usage ;;
    build) cmd_build "$@" ;;
    deploy) cmd_deploy "$@" ;;
    dev) cmd_dev "$@" ;;
    test) need_cmd cargo; cargo test --workspace "$@" ;;
    agent) cmd_agent "$@" ;;
    dash) cmd_dash "$@" ;;
    clean) cmd_clean "$@" ;;
    *) err "未知命令: $cmd"; usage >&2; exit 1 ;;
  esac
}

main "$@"
