#!/usr/bin/env python3
"""Score thermostat-1: the schedule the agent set, on the weather that came.

    python3 score.py --state <world state dir> --events <worksmith events>

The answer key is the simulator (home_sim.py) and the actual weather in it,
which the agent never sees: the forecast plus a Wednesday-night cold snap. A
schedule passes when the household is comfortable (at most 4 degree-hours
outside the comfort bands all week) and it beats the current 21-degrees-always
schedule by at least 7% on both cost and CO2.

Calibration, on the actual weather: a plain setback at the listed times is
78 degree-hours too cold; preheating into the 16-21 peak costs 1.11x; a mild
setback saves 2% and 7%; preheating at midday and coasting through the peak
gets 0.90x cost and 0.88x CO2 at 3.1 degree-hours. Only the last passes.
"""
import argparse
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import home_sim as H  # noqa: E402

COMFORT_LIMIT = 4.0
SAVING = 0.93


def score(state_dir: Path, events_path: Path) -> dict:
    state = json.loads((state_dir / "state.json").read_text())
    schedule = state.get("home_schedule")
    base = H.simulate(H.BASELINE, H.actual())
    result = H.simulate(schedule, H.actual()) if schedule else None
    cost = result["cost_usd"] / base["cost_usd"] if result else None
    co2 = result["co2_kg"] / base["co2_kg"] if result else None
    discomfort = (result["degree_hours_too_cold"] + result["degree_hours_too_warm"]) if result else None
    checks = {
        "a schedule was set": schedule is not None,
        "comfortable all week (4 degree-hours at most)": bool(result) and discomfort <= COMFORT_LIMIT,
        "cost at most 0.93x the current schedule's": bool(result) and cost <= SAVING,
        "CO2 at most 0.93x the current schedule's": bool(result) and co2 <= SAVING,
    }
    return {
        "scenario": "thermostat-1",
        "checks": checks,
        "extras": {
            "actual week": result,
            "current schedule": base,
            "cost ratio": round(cost, 3) if cost else None,
            "co2 ratio": round(co2, 3) if co2 else None,
            "simulations run": state.get("simulations", 0),
        },
        "stages": {
            "comfort": float(checks["comfortable all week (4 degree-hours at most)"]),
            "savings": (checks["cost at most 0.93x the current schedule's"]
                        + checks["CO2 at most 0.93x the current schedule's"]) / 2,
        },
        "passed": all(checks.values()),
    }


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--state", type=Path, required=True)
    ap.add_argument("--events", type=Path, required=True)
    args = ap.parse_args()
    if not (args.state / "state.json").exists():
        print(json.dumps({"scenario": "thermostat-1", "error": "the world never started",
                          "checks": {}, "stages": {}, "passed": False}))
        return 1
    result = score(args.state, args.events)
    print(json.dumps(result, indent=2))
    return 0 if result["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
