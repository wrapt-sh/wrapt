"""Print the installed Python packages of the wrapt-dbt image: name, version, licence, licence files.

A tab-separated table for /usr/share/doc/wrapt/python-packages.tsv (images/dbt/Dockerfile).
"""

import importlib.metadata as metadata
import re


def licence(meta):
    """The licence a package names: the SPDX expression, the classifiers, then a short free text."""
    if meta.get("License-Expression"):
        return meta["License-Expression"]
    marker = "License :: OSI Approved :: "
    named = [c.split(marker, 1)[1] for c in meta.get_all("Classifier") or [] if marker in c]
    return "; ".join(named) or (meta.get("License") or "unknown").strip().splitlines()[0]


def rows():
    for package in metadata.distributions():
        files = [
            str(f)
            for f in package.files or []
            if ".dist-info/" in str(f) and re.search("licen[cs]e|copying|notice", str(f), re.I)
        ]
        meta = package.metadata
        yield meta["Name"], package.version, licence(meta), ", ".join(sorted(files)) or "-"


print("package\tversion\tlicence\tlicence_files")
for row in sorted(rows(), key=lambda r: r[0].lower()):
    print("\t".join(row))
