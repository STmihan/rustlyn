"""Public projects of the corpus, at the commits the corpus pins: fetch, copy, restore."""

import os
import pathlib
import shutil
import subprocess
import sys

# name: (repository, commit, what `dotnet restore` is given)
PROJECTS = {
    "Newtonsoft.Json": (
        "https://github.com/JamesNK/Newtonsoft.Json.git",
        "52fa3aef1f2cadcd3a3f874251eddc98d3efbbaa",
        ["Src/Newtonsoft.Json/Newtonsoft.Json.csproj", "Src/Newtonsoft.Json.Tests/Newtonsoft.Json.Tests.csproj"],
    ),
    "serilog": (
        "https://github.com/serilog/serilog.git",
        "f951c20cbccf2154eb09920437bd95e8b37f75c0",
        ["src/Serilog/Serilog.csproj", "test/Serilog.Tests/Serilog.Tests.csproj"],
    ),
    "FluentValidation": (
        "https://github.com/FluentValidation/FluentValidation.git",
        "5903fa65863ec66dabf10646b9c09b33130a03e8",
        ["FluentValidation.sln"],
    ),
    "Polly": (
        "https://github.com/App-vNext/Polly.git",
        "2f2627dd1dc7e28d3112aef375ad55f4152c45fb",
        ["src/Polly.Core/Polly.Core.csproj", "src/Polly/Polly.csproj", "src/Polly.Extensions/Polly.Extensions.csproj"],
    ),
    "UniTask": (
        "https://github.com/Cysharp/UniTask.git",
        "bb18bb4a2cf4ecd48514823b6a9b29a1574e9b72",
        ["src/UniTask.NetCore/UniTask.NetCore.csproj"],
    ),
    "markdig": (
        "https://github.com/xoofx/markdig.git",
        "cb5bff386939a02c506417748a911e92a929890f",
        ["src/Markdig/Markdig.csproj", "src/Markdig.Tests/Markdig.Tests.csproj"],
    ),
    "language-ext": (
        "https://github.com/louthy/language-ext.git",
        "54d27a2d76cf3f14b964ce1ab421ae80a080bb7a",
        ["LanguageExt.Core/LanguageExt.Core.csproj"],
    ),
}


def run(*command, cwd=None, check=True):
    print("+", *command, flush=True)
    return subprocess.run(command, cwd=cwd, check=check)


def fetch(name, into):
    """Clones `name`, unless it is there."""
    repository, commit, _ = PROJECTS[name]
    folder = pathlib.Path(into) / name
    if (folder / ".git" / "fetched").exists():
        return folder
    folder.mkdir(parents=True, exist_ok=True)
    git = ["git", "-c", "core.longpaths=true", "-c", "core.autocrlf=false"]
    run(*git, "init", "-q", cwd=folder)
    run(*git, "fetch", "-q", "--depth", "1", repository, commit, cwd=folder)
    run(*git, "checkout", "-q", "FETCH_HEAD", cwd=folder)
    # Any SDK will do: the projects pin versions the machine may not have.
    pin = folder / "global.json"
    if pin.exists():
        pin.rename(folder / "global.json.off")
    (folder / ".git" / "fetched").write_text(commit)
    return folder


def copy(name, folder, to):
    """A copy for one server, restored where it is: the servers write into the project."""
    if os.path.exists(to):
        shutil.rmtree(to)
    shutil.copytree(folder, to, ignore=shutil.ignore_patterns(".git"), symlinks=True)
    for item in PROJECTS[name][2]:
        run("dotnet", "restore", item, "--nologo", "-v", "q", "-p:NuGetAudit=false", cwd=to, check=False)
    return pathlib.Path(to)


if __name__ == "__main__":
    for wanted in sys.argv[2:]:
        fetch(wanted, sys.argv[1])
