"""Exercise only account_setting from the pinned account mapping checkout."""

import ast
import hashlib
import json
import sys
from pathlib import Path
from types import SimpleNamespace

source = Path(sys.argv[1], "app/collectors/__init__.py").read_bytes()
# 2391fbcf78073e44a4550a60c1a745b3553a98a5
if hashlib.sha256(source).hexdigest() != "c0fe2e8ca60956e9dbeee527561bb234a2b337d2a9db7a0737c0271c418fecf8":
    raise ValueError("unexpected account mapping reference")

# Do not import the application or instantiate any collector.
function = next(n for n in ast.parse(source).body if isinstance(n, ast.FunctionDef) and n.name == "account_setting")
namespace = {"_COLLECTOR_ARGS": {"storj": ["?api_url"]}}
exec(compile(ast.Module(body=[function], type_ignores=[]), "<account_setting>", "exec"), namespace)


def example(collector):
    namespace["catalog"] = SimpleNamespace(get_service=lambda slug: {"collector": collector})
    # Membership only. There are no configuration values.
    keys = {"storj_api_url"}
    decisions = [namespace["account_setting"]("storj", present) == "storj_api_url" for present in (set(), keys)]
    return [collector, decisions]


print(
    json.dumps([example({}), example({"account_setting_optional": False}), example({"account_setting_optional": True})])
)
