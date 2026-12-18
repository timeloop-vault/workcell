"""Shared header redaction for the stubs: only the three known fake values may ever be logged."""
KNOWN = {
    "placeholder-not-a-secret",
    "sk-ant-oat01-fake-not-a-real-token",
    "fake-upstream-subscription-token",
}
SENSITIVE = {"authorization", "x-api-key", "cookie", "proxy-authorization"}


def redact_value(name, value):
    if name.lower() not in SENSITIVE:
        return value
    bare = value[7:] if value.startswith("Bearer ") else value
    return value if bare in KNOWN else "<redacted len=%d>" % len(value)


def redact_headers(items):
    return [[k, redact_value(k, v)] for k, v in items]
