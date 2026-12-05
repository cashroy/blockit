"""S16: would a second model as a *veto* help? Offline, from recorded trials.

Replays the cascade (score.rs `judge` + 2-of-3 voter, as tools/eval/src/sweep.rs)
on v1's trials, and with a checker: a crop v1 calls Weak/Positive is cleared
when the checker's explicit score on the same crop is < tau. Both runs plan
the same crops (planning doesn't depend on the model), so crops line up.

    python -I tools/train/veto.py V1_trials.json CHECKER_trials.json [more pairs...]
Pairs are given as A,B; prints blocked/total per strictness for each tau.
"""
import json
import sys

T = {  # name: (flag, sure, det, sexy_weight, tier)
    "Standard": (0.35, 0.93, 0.40, 0.0, 1),
    "apps-Std": (0.40, 0.97, 0.50, 0.0, 1),
    "Strict": (0.20, 0.85, 0.30, 0.5, 2),
    "apps-Strict": (0.35, 0.93, 0.40, 0.0, 2),
}


def judge(c, t):
    flag, sure, det, sw, tier = t
    s = c["explicit"] + sw * c["sexy"]
    if s >= sure:
        return 2
    if s >= flag:
        d = c["det"]
        return 2 if d is not None and d[tier] >= det else 1
    return 0


def blocked(trial, t, chk=None, tau=None):
    hist = []
    for si, scan in enumerate(trial["scans"]):
        v = 0
        for ci, c in enumerate(scan):
            cv = judge(c, t)
            if cv and chk is not None:
                try:
                    if chk["scans"][si][ci]["explicit"] < tau:
                        cv = 0
                except IndexError:
                    pass
            v = max(v, cv)
        hist = (hist + [v >= 1])[-3:]
        if v == 2 or (v == 1 and sum(hist) >= 2):
            return True
    return False


def main():
    taus = [None, 0.02, 0.05, 0.1, 0.2, 0.3, 0.5]
    for pair in sys.argv[1:]:
        a, b = pair.split(",")
        A, B = json.load(open(a)), json.load(open(b))
        assert len(A) == len(B), "trial counts differ"
        mis = sum(
            len(x["scans"]) != len(y["scans"]) or any(len(p) != len(q) for p, q in zip(x["scans"], y["scans"]))
            for x, y in zip(A, B)
        )
        print(f"== {a}  vs checker {b}  ({len(A)} trials, {mis} with different crops)")
        for name, t in T.items():
            row = []
            for tau in taus:
                n = sum(blocked(x, t, None if tau is None else y, tau) for x, y in zip(A, B))
                row.append(f"{'v1' if tau is None else tau}:{n}")
            print(f"  {name:<12} " + "  ".join(row) + f"   (of {len(A)})")


if __name__ == "__main__":
    main()
