#!/usr/bin/env python3
"""Generates `vectors.json`: Stripe-Signature test vectors for `tests/webhook.rs` (DT7a, D14).

Opt-in. It never runs in CI; `vectors.json` is checked in and the Rust tests only read it.

How to run (from this directory), in a throwaway virtual environment outside the repository:

    python3 -m venv /tmp/stripe-venv
    /tmp/stripe-venv/bin/pip install stripe==16.0.1
    /tmp/stripe-venv/bin/python generate.py

Signatures are made with the official library's own helper
(`stripe.WebhookSignature.generate_signature_header`, plus the same HMAC-SHA256 for headers it
cannot build, such as several `v1`). Every vector is then confirmed with
`stripe.WebhookSignature.verify_header`: valid vectors must verify there and invalid ones must
fail there. The library has no future-timestamp check and reads only the first `t`; the two
vectors that differ for that reason carry `"library": "accepts"` and the script asserts it.
Without the library the script falls back to Python's `hmac` (the algorithm Stripe documents)
and records `"generator": "python-hmac-fallback"`.

All data is fictional: the secrets, the bodies and the timestamps are fixed.
"""
import hashlib
import hmac
import json
import pathlib
import sys
from unittest import mock

try:
    import stripe

    GENERATOR = "stripe-python==" + stripe.VERSION
except ImportError:
    stripe = None
    GENERATOR = "python-hmac-fallback"

NOW = 1795000000  # the instant every vector is checked at (fixed, 2026-11-18T09:46:40Z)
TOLERANCE = 300
SECRET_A = "whsec_DT7aFixtureSecretA0000000000000000"
SECRET_B = "whsec_DT7aFixtureSecretB0000000000000000"
SECRET_C = "whsec_DT7aFixtureSecretC0000000000000000"

BODY = (
    '{"id":"evt_DT7aFixture0001","object":"event","api_version":"2024-11-20.acacia",'
    '"created":1794999990,"livemode":false,"type":"customer.created",'
    '"data":{"object":{"id":"cus_DT7aFixture0001","object":"customer",'
    '"email":"jane.roe@acme.example","name":"Jane Roe (fixture)"}}}'
)
BODY_UNICODE = (
    '{"id":"evt_DT7aFixture0002","object":"event","type":"customer.updated",'
    '"data":{"object":{"id":"cus_DT7aFixture0002","object":"customer",'
    '"name":"Zoë Müller-山田 (fixture)","email":"zoe@globex.example"}}}'
)


def mac(secret, t, body):
    return hmac.new(secret.encode(), f"{t}.{body}".encode(), hashlib.sha256).hexdigest()


def header(t, sigs, extra=()):
    parts = [f"t={t}"] + [f"v1={s}" for s in sigs] + list(extra)
    return ",".join(parts)


def signed(secret, body, t):
    """One `t=…,v1=…` header, by the library when present."""
    if stripe is not None:
        return stripe.WebhookSignature.generate_signature_header(body, secret, timestamp=t)
    return header(t, [mac(secret, t, body)])


def vec(name, hdr, body, secrets, expected, **extra):
    v = {"name": name, "header": hdr, "body": body, "secrets": secrets, "now": NOW, "expected": expected}
    v.update(extra)
    return v


def build():
    t = NOW - 10
    ok_a = signed(SECRET_A, BODY, t)
    sig_a = mac(SECRET_A, t, BODY)
    sig_b = mac(SECRET_B, t, BODY)
    sig_c = mac(SECRET_C, t, BODY)
    bad = "0" * 64
    tampered = BODY.replace("Jane", "June")
    v = [
        vec("valid single secret", ok_a, BODY, [SECRET_A], "ok"),
        vec("valid unicode body", signed(SECRET_A, BODY_UNICODE, t), BODY_UNICODE, [SECRET_A], "ok"),
        vec("roll: signed by the old secret", signed(SECRET_A, BODY, t), BODY, [SECRET_B, SECRET_A], "ok"),
        vec("roll: signed by the new secret", signed(SECRET_B, BODY, t), BODY, [SECRET_A, SECRET_B], "ok"),
        vec("roll: header carries both signatures", header(t, [sig_a, sig_b]), BODY, [SECRET_B], "ok"),
        vec("several v1, only the last is valid", header(t, [bad, sig_c, bad, sig_a]), BODY, [SECRET_A], "ok"),
        vec("v0 beside a valid v1", f"t={t},v0={bad},v1={sig_a}", BODY, [SECRET_A], "ok"),
        vec("v0 only", f"t={t},v0={sig_a}", BODY, [SECRET_A], "malformed"),
        vec("tampered body", ok_a, tampered, [SECRET_A], "bad_signature"),
        vec("wrong secret", ok_a, BODY, [SECRET_B, SECRET_C], "bad_signature"),
        vec("two v1, neither matches a secret", header(t, [sig_b, sig_c]), BODY, [SECRET_A], "bad_signature"),
        vec("signature made over a different timestamp", f"t={t + 1},v1={sig_a}", BODY, [SECRET_A], "bad_signature"),
        vec("exactly at the tolerance (past)", signed(SECRET_A, BODY, NOW - TOLERANCE), BODY, [SECRET_A], "ok"),
        vec("expired by one second", signed(SECRET_A, BODY, NOW - TOLERANCE - 1), BODY, [SECRET_A], "bad_signature"),
        vec("expired long ago", signed(SECRET_A, BODY, NOW - 86400), BODY, [SECRET_A], "bad_signature"),
        vec("exactly at the tolerance (future)", signed(SECRET_A, BODY, NOW + TOLERANCE), BODY, [SECRET_A], "ok"),
        vec(
            "future by one second beyond the tolerance",
            signed(SECRET_A, BODY, NOW + TOLERANCE + 1),
            BODY,
            [SECRET_A],
            "bad_signature",
            library="accepts",
        ),
        vec("malformed: no t", f"v1={sig_a}", BODY, [SECRET_A], "malformed"),
        vec("malformed: two t", f"t={t},t={t},v1={sig_a}", BODY, [SECRET_A], "malformed", library="accepts"),
        vec("malformed: t is not a number", f"t=abc,v1={sig_a}", BODY, [SECRET_A], "malformed"),
        vec("malformed: non-hex v1", f"t={t},v1={'z' * 64}", BODY, [SECRET_A], "malformed"),
        vec("malformed: v1 too short", f"t={t},v1={sig_a[:62]}", BODY, [SECRET_A], "malformed"),
        vec("malformed: v1 too long", f"t={t},v1={sig_a}00", BODY, [SECRET_A], "malformed"),
        vec("malformed: v1 in upper case", f"t={t},v1={sig_a.upper()}", BODY, [SECRET_A], "malformed"),
        vec("malformed: a pair without =", f"t={t},v1", BODY, [SECRET_A], "malformed"),
        vec("malformed: empty header", "", BODY, [SECRET_A], "malformed"),
        vec("malformed: t only", f"t={t}", BODY, [SECRET_A], "malformed"),
    ]
    return v


def library_accepts(vector):
    """What the official library says about a vector at the fixed `now`."""
    last = None
    for secret in vector["secrets"]:
        try:
            with mock.patch("time.time", return_value=float(NOW)):
                stripe.WebhookSignature.verify_header(vector["body"], vector["header"], secret, TOLERANCE)
            return True
        except Exception as e:  # noqa: BLE001 - any failure is a rejection
            last = e
    return False


def confirm(vectors):
    for v in vectors:
        expect = v["expected"] == "ok" or v.get("library") == "accepts"
        got = library_accepts(v)
        if got != expect:
            sys.exit(f"library disagrees on {v['name']!r}: accepts={got}, expected {expect}")


def main():
    vectors = build()
    if stripe is not None:
        confirm(vectors)
    out = {
        "generator": GENERATOR,
        "note": "Fictional bodies and secrets. now is a fixed Unix time in seconds; tolerance is 300 s.",
        "tolerance_secs": TOLERANCE,
        "vectors": vectors,
    }
    path = pathlib.Path(__file__).with_name("vectors.json")
    path.write_text(json.dumps(out, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {len(vectors)} vectors with {GENERATOR}")


if __name__ == "__main__":
    main()
