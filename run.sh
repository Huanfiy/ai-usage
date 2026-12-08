#!/usr/bin/env bash
# 本机开发与构建入口。任意目录执行均可。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT"

MUSL_TARGET="x86_64-unknown-linux-musl"
PRICING_SNAPSHOT="crates/dash/pricing/litellm-snapshot.json"
AGENT_SERVICE="ai-usage-agent.service"
DEV_DASH_PORT=13847
DEV_PANEL_PORT=13848
DEV_UI_PORT=15173
DEV_PIDS=()
DEV_DIR=""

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
  dev [agent|dash] [--ui] [--no-join]
                          即用即清的隔离开发环境（默认 dash + agent 一对并自动配对；
                          不碰 3847/3848 主服务与本机配置，退出自动清理临时目录）
  test [...]              cargo test --workspace；其余参数原样转发
  agent [release] [...]   转发给 ai-usage-agent；agent reload 重编并重启 user service
  dash  [release] [...]   转发给 ai-usage-dash
  clean [all]             清理构建产物；all 含 node_modules

示例:
  ./run.sh dev            # 隔离的看板 + 采集端一对（自动配对并首轮同步）
  ./run.sh dev --ui       # 同上，额外挂上 Vite 前端热更新
  ./run.sh dev agent      # 只起隔离采集端面板
  ./run.sh dev dash --ui  # 只起隔离看板 + Vite 热更新
  ./run.sh build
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
    dev) cmd_dev "$@" ;;
    test) need_cmd cargo; cargo test --workspace "$@" ;;
    agent) cmd_agent "$@" ;;
    dash) cmd_dash "$@" ;;
    clean) cmd_clean "$@" ;;
    *) err "未知命令: $cmd"; usage >&2; exit 1 ;;
  esac
}

main "$@"
