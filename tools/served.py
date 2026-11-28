"""Which contract operations um-api serves. Run from the repo root: python3 tools/served.py"""
import re, glob, yaml
spec = yaml.safe_load(open("contracts/openapi.yaml"))

def norm(p):
    p = re.sub(r"^/api", "", p)
    return re.sub(r"\{[^}]+\}|:[a-zA-Z_]+|\*[a-zA-Z_]+", "{}", p)

ops = [(m.upper(), norm(p), p) for p, item in spec["paths"].items()
       for m in item if m in ("get", "post", "put", "patch", "delete")]
served = set()
for f in glob.glob("services/um-api/src/routes/*.rs"):
    src = open(f).read()
    for m in re.finditer(r'\.route\(\s*"([^"]+)",', src):
        # the rest of this .route( call, up to its matching close paren
        depth, i = 1, m.end()
        while depth and i < len(src):
            depth += {"(": 1, ")": -1}.get(src[i], 0)
            i += 1
        body = src[m.end():i]
        for verb in re.findall(r"\b(get|post|put|patch|delete)\(", body):
            served.add((verb.upper(), norm(m.group(1))))
missing = [(v, raw) for v, n, raw in ops if (v, n) not in served]
print(len(ops), "operations;", len(ops) - len(missing), "served;", len(missing), "not")
for v, raw in sorted(missing, key=lambda x: x[1]):
    print(f"  {v:6} {raw}")
