#!/usr/bin/env python3
"""Refresh crates/dash/pricing/litellm-snapshot.json from LiteLLM (MIT)."""
import json
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

URL = "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json"
# 同一文件的镜像，GitHub raw 不稳时依次回退（jsDelivr 对分支引用有最长 12h 缓存）。
MIRRORS = [
    URL,
    "https://cdn.jsdelivr.net/gh/BerriAI/litellm@main/model_prices_and_context_window.json",
]
OUT = Path(__file__).resolve().parents[1] / "crates/dash/pricing/litellm-snapshot.json"


def fetch() -> dict:
    errors = []
    for url in MIRRORS:
        try:
            with urllib.request.urlopen(url, timeout=60) as resp:
                return json.load(resp)
        except Exception as exc:  # noqa: BLE001 - 任一镜像失败都换下一个
            errors.append(f"{url}: {exc}")
    raise SystemExit("拉取上游价目表失败:\n  " + "\n  ".join(errors))


TIER_THRESHOLDS = (
    (200_000, "200k"),
    (272_000, "272k"),
)


def main() -> None:
    data = fetch()
    models = {}
    for key, value in data.items():
        if not isinstance(value, dict):
            continue
        inp = value.get("input_cost_per_token")
        out = value.get("output_cost_per_token")
        if inp is None and out is None:
            continue
        base_inp = float(inp or 0)
        base_out = float(out or 0)
        row = {"input": base_inp, "output": base_out}
        cr = value.get("cache_read_input_token_cost") or value.get("input_cost_per_token_cache_hit")
        cw = value.get("cache_creation_input_token_cost")
        rs = value.get("output_cost_per_reasoning_token")
        if cr is not None:
            row["cache_read"] = float(cr)
        if cw is not None:
            row["cache_write"] = float(cw)
        if rs is not None:
            row["reasoning"] = float(rs)
        tiers = []
        for min_ctx, tag in TIER_THRESHOLDS:
            t_inp = value.get(f"input_cost_per_token_above_{tag}_tokens")
            t_out = value.get(f"output_cost_per_token_above_{tag}_tokens")
            if t_inp is None and t_out is None:
                continue
            tier = {
                "min_context_tokens": min_ctx,
                "input": float(base_inp if t_inp is None else t_inp),
                "output": float(base_out if t_out is None else t_out),
            }
            t_cr = value.get(f"cache_read_input_token_cost_above_{tag}_tokens")
            t_cw = value.get(f"cache_creation_input_token_cost_above_{tag}_tokens")
            t_rs = value.get(f"output_cost_per_reasoning_token_above_{tag}_tokens")
            if t_cr is not None:
                tier["cache_read"] = float(t_cr)
            if t_cw is not None:
                tier["cache_write"] = float(t_cw)
            if t_rs is not None:
                tier["reasoning"] = float(t_rs)
            tiers.append(tier)
        if tiers:
            row["tiers"] = tiers
        models[key] = row
    payload = {
        "source": URL,
        "license": "MIT",
        "updated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "models": models,
    }
    OUT.write_text(json.dumps(payload, separators=(",", ":"), ensure_ascii=False) + "\n")
    print(f"wrote {len(models)} models -> {OUT}")


if __name__ == "__main__":
    main()
