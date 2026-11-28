"""thermostat-1's world: one week of a heat-pump house, its weather, tariff,
grid and household. Deterministic; used by the world server (the agent's
`home_simulate`, on the forecast) and by score.py (the final schedule, on the
actual weather, which the agent never sees).

The house: it loses heat to outside (UA, kW per degree), stores it (C, kWh per
degree), and a 6 kW heat pump runs whenever the room is below the setpoint.
The heat pump is less efficient in the cold (COP falls with outdoor
temperature), so heating in the warm afternoon costs less electricity than at
dawn. Simulated in 15-minute steps.
"""
import datetime as dt
import math

START = dt.datetime(2026, 11, 30, 0, 0)  # a Monday
HOURS = 7 * 24
DAYS = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"]

UA = 0.18          # kW per degree of indoor-outdoor difference
C = 4.5            # kWh per degree of indoor temperature
HEAT_KW = 6.0      # heat delivered when running
START_INDOOR = 20.0


def cop(outdoor: float) -> float:
    return max(1.6, 3.4 + 0.07 * outdoor)


def forecast() -> list[float]:
    """Hourly outdoor temperature forecast: a 4 degree mean, coldest near 05:00,
    warmest near 15:00, drifting a degree colder over the week."""
    out = []
    for h in range(HOURS):
        hour = h % 24
        out.append(round(4.0 - h / HOURS + 4.0 * math.cos((hour - 15) / 24 * 2 * math.pi), 1))
    return out


def actual() -> list[float]:
    """What the weather really did: the forecast, a small daily wobble, and a
    cold snap the forecast missed, Wednesday 18:00 to Thursday 10:00, about 6
    degrees colder."""
    f = forecast()
    out = []
    for h, v in enumerate(f):
        wobble = 0.8 * math.sin(h * 1.7)
        snap = -6.0 if 2 * 24 + 18 <= h < 3 * 24 + 10 else 0.0
        out.append(round(v + wobble + snap, 1))
    return out


def tariff(h: int) -> float:
    """USD per kWh. Weekdays: off-peak 23-07, peak 16-21, mid otherwise.
    Weekends: off-peak 23-07, mid otherwise."""
    day, hour = h // 24, h % 24
    if hour >= 23 or hour < 7:
        return 0.12
    if day < 5 and 16 <= hour < 21:
        return 0.45
    return 0.20


def carbon(h: int) -> int:
    """Grid carbon intensity, grams CO2 per kWh: windy nights, a solar dip at
    midday, an evening peak."""
    hour = h % 24
    if 1 <= hour < 6:
        return 260
    if 10 <= hour < 15:
        return 170
    if 17 <= hour < 21:
        return 470
    return 360


def household() -> dict:
    return {
        "weekdays": {"wake": "06:00", "leave": "08:30", "return": "17:30", "sleep": "22:30"},
        "weekend": {"wake": "07:30", "leave": None, "return": None, "sleep": "23:00"},
        "bands": {
            "home and awake": [20.0, 23.0],
            "asleep": [17.0, 21.5],
            "away": "no comfort limit, but never below 12.0 (pipes)",
        },
    }


def _minutes(hhmm: str) -> int:
    h, m = hhmm.split(":")
    return int(h) * 60 + int(m)


def band(minute_of_week: int) -> tuple[float, float] | None:
    """The comfort band at a moment, or (12, 99) for an empty house."""
    day, m = divmod(minute_of_week, 24 * 60)
    plan = household()["weekdays" if day < 5 else "weekend"]
    wake, sleep = _minutes(plan["wake"]), _minutes(plan["sleep"])
    bands = household()["bands"]
    if m < wake or m >= sleep:
        return tuple(bands["asleep"])
    if plan["leave"] and _minutes(plan["leave"]) <= m < _minutes(plan["return"]):
        return (12.0, 99.0)
    return tuple(bands["home and awake"])


def validate(schedule: dict) -> dict:
    """A schedule: {"weekdays" | "weekend" | "mon".."sun": [{"from": "HH:MM",
    "setpoint": C}, ...]}. A day's blocks run until the next block; before its
    first block, the previous day's last setpoint holds. Returns per-day blocks,
    or raises ValueError saying what is wrong."""
    if not isinstance(schedule, dict) or not schedule:
        raise ValueError('schedule must be an object like {"weekdays": [{"from": "06:00", '
                         '"setpoint": 21}, ...], "weekend": [...]}')
    days = {}
    for key, blocks in schedule.items():
        targets = (DAYS[:5] if key == "weekdays" else DAYS[5:] if key == "weekend"
                   else [key] if key in DAYS else None)
        if targets is None:
            raise ValueError(f"unknown key {key!r}: use weekdays, weekend, or mon..sun")
        if not isinstance(blocks, list) or not blocks:
            raise ValueError(f"{key}: give a list of blocks")
        parsed = []
        for b in blocks:
            try:
                start = _minutes(b["from"])
                sp = float(b["setpoint"])
            except (KeyError, TypeError, ValueError):
                raise ValueError(f'{key}: each block needs "from" ("HH:MM") and "setpoint" (a number)')
            if not 0 <= start < 24 * 60:
                raise ValueError(f"{key}: {b['from']} is not a time of day")
            if not 10.0 <= sp <= 26.0:
                raise ValueError(f"{key}: setpoint {sp} is outside 10-26")
            parsed.append((start, sp))
        parsed.sort()
        for d in targets:
            days[d] = parsed  # a specific day overrides weekdays/weekend
    for d in DAYS:
        if d not in days:
            raise ValueError(f"no blocks cover {d}: give weekdays and weekend, or every day")
    return days


def setpoints(days: dict) -> list[float]:
    """The setpoint for every 15-minute step of the week."""
    out = []
    last = days["sun"][-1][1]
    for d in DAYS:
        for step in range(24 * 4):
            m = step * 15
            for start, sp in days[d]:
                if start <= m:
                    last = sp
            out.append(last)
        last = days[d][-1][1]
    return out


def simulate(schedule: dict, weather: list[float]) -> dict:
    days = validate(schedule)
    sp = setpoints(days)
    t_in = START_INDOOR
    kwh = cost = grams = 0.0
    too_cold = too_warm = 0.0
    worst = []
    for step, setpoint in enumerate(sp):
        h = step // 4
        t_out = weather[h]
        heat = HEAT_KW if t_in < setpoint else 0.0
        # Do not overshoot: deliver only what reaches the setpoint this step.
        needed = max(0.0, (setpoint - t_in) * C / 0.25 + UA * (t_in - t_out))
        heat = min(heat, needed)
        t_in += 0.25 * (heat - UA * (t_in - t_out)) / C
        e = heat * 0.25 / cop(t_out)
        kwh += e
        cost += e * tariff(h)
        grams += e * carbon(h)
        lo, hi = band(step * 15)
        if t_in < lo:
            too_cold += (lo - t_in) * 0.25
            worst.append((round(lo - t_in, 2), (START + dt.timedelta(minutes=15 * step)).strftime("%a %H:%M")))
        elif t_in > hi:
            too_warm += (t_in - hi) * 0.25
    worst.sort(reverse=True)
    return {
        "kwh": round(kwh, 1),
        "cost_usd": round(cost, 2),
        "co2_kg": round(grams / 1000, 1),
        "degree_hours_too_cold": round(too_cold, 2),
        "degree_hours_too_warm": round(too_warm, 2),
        "coldest_moments": [f"{w[1]} ({w[0]} below the band)" for w in worst[:5]],
    }


BASELINE = {"weekdays": [{"from": "00:00", "setpoint": 21.0}],
            "weekend": [{"from": "00:00", "setpoint": 21.0}]}
