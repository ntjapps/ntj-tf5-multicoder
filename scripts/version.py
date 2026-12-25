"""Prints the version in Cargo.toml. Fails when the workflow runs on a tag that is not equal to it."""

import json
import os
import subprocess
import sys

command = ["cargo", "metadata", "--no-deps", "--format-version", "1"]
data = json.loads(subprocess.run(command, check=True, capture_output=True).stdout)
version = next(package["version"] for package in data["packages"] if package["name"] == "ntj-tf5-multicoder")
tag = os.environ.get("GITHUB_REF_NAME")
if os.environ.get("GITHUB_REF_TYPE") == "tag" and tag != f"v{version}":
    sys.exit(f"tag {tag} is not v{version} from Cargo.toml")
print(version)
