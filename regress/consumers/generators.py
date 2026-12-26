"""A solution of two projects with a real source generator, run by the generator host.

    python generators.py --exe EXE --genhost HOST --name B --work DIR --out FILE

What has to come out is known at every step, so a server is checked against that and not only
against the other one.
"""

import json
import os
import pathlib
import shutil
import subprocess
import sys
import time

import session as script
from lspclient import FULL_CAPS

PROJECT = """<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <TargetFramework>net8.0</TargetFramework>
    <LangVersion>latest</LangVersion>
    <Nullable>enable</Nullable>
    <ImplicitUsings>enable</ImplicitUsings>
  </PropertyGroup>
  <ItemGroup>
    {items}
  </ItemGroup>
</Project>
"""
TOOLKIT = '<PackageReference Include="CommunityToolkit.Mvvm" Version="8.4.0" />'
MODEL = """using CommunityToolkit.Mvvm.ComponentModel;
using CommunityToolkit.Mvvm.Input;
namespace Models;
public partial class Person : ObservableObject
{
    [ObservableProperty] private string _name = "";
    [ObservableProperty] private int _age;
    [RelayCommand] private void Greet() { System.Console.WriteLine(Name); }
}
"""
USER = """namespace App;
public class Window
{
    public string Show(Models.Person person)
    {
        person.GreetCommand.Execute(null);
        return person.Name + person.Age;
    }
}
"""
CONFIG = """<?xml version="1.0" encoding="utf-8"?>
<configuration><packageSources><clear />
<add key="nuget.org" value="https://api.nuget.org/v3/index.json" /></packageSources></configuration>
"""


class Generators(script.Session):
    def __init__(self, args):
        super().__init__(args)
        self.checks = []

    def errors(self, rel):
        answer = self.server.request("textDocument/diagnostic", {"textDocument": {"uri": self.uri(rel)}}, 120)
        items = (answer.get("result") or {}).get("items")
        if items is None:
            return None
        return sorted(f"{item['code']} {item['message']}" for item in items if item.get("severity") == 1)

    def expect(self, name, question, right, timeout=90):
        """Waits until `question` answers what `right` accepts; a wrong answer that stays is a problem."""
        started = time.monotonic()
        while True:
            found = question()
            if right(found):
                break
            if time.monotonic() - started > timeout:
                self.problems.append(f"{self.stage}: {name}: still {json.dumps(found, ensure_ascii=False)[:600]}")
                break
            time.sleep(0.2)
        # It has to stay right as well: what comes late may undo it.
        time.sleep(2)
        again = question()
        if right(found) and not right(again):
            self.problems.append(f"{self.stage}: {name}: right, and then {json.dumps(again, ensure_ascii=False)[:600]}")
        self.times[f"{self.stage}: {name}"] = round(time.monotonic() - started - 2, 1)
        self.record(name, again)

    def clean(self, name, *rels, timeout=90):
        for rel in rels:
            self.expect(f"{name}: no errors in {rel}", lambda rel=rel: self.errors(rel), lambda e: e == [], timeout)

    def stage_run(self, name, action):
        self.stage = name
        try:
            action()
        except Exception as error:  # noqa: BLE001
            self.problems.append(f"{name}: {type(error).__name__}: {error}")
            if self.server:
                self.collect()
                self.server.kill()
        print(f"{self.args.name} {name}: {len(self.problems)} problems", flush=True)
        self.store()

    def begin(self):
        self.start(FULL_CAPS)
        self.server.wait_quiescent()
        for rel in ("Models/Person.cs", "App/Window.cs"):
            self.open(rel)

    def replace(self, rel, old, new):
        at = self.text[rel].index(old)
        self.change(rel, at, at + len(old), new)

    def first(self):
        self.begin()
        self.clean("cold", "Models/Person.cs", "App/Window.cs", timeout=180)
        text = self.text["App/Window.cs"]
        self.about_position("App/Window.cs", text, text.index("person.Name") + 8)
        self.about_position("App/Window.cs", text, text.index("GreetCommand") + 2)
        self.about_file("App/Window.cs", text)
        self.ask("generated", "workspace/symbol", {"query": "GreetCommand"})
        self.virtuals(None)
        if not self.virtual:
            self.problems.append("first: a generated member has no document")

    def edits(self):
        # The generated property goes with the field, and its user has an error.
        self.replace("Models/Person.cs", "_age;", "_years;")
        self.save("Models/Person.cs")
        self.expect("renamed field: CS1061", lambda: self.errors("App/Window.cs"),
                    lambda e: e is not None and len(e) == 1 and e[0].startswith("CS1061") and "Age" in e[0])
        self.replace("App/Window.cs", "person.Age", "person.Years")
        self.save("App/Window.cs")
        self.clean("user follows", "Models/Person.cs", "App/Window.cs")
        # A body the generator does not read.
        self.replace("Models/Person.cs", "WriteLine(Name)", "WriteLine(Name + Years)")
        self.save("Models/Person.cs")
        self.clean("body", "Models/Person.cs", "App/Window.cs")
        # Another class in a file of its own, made outside the editor.
        self.write("Models/Order.cs", MODEL.replace("Person", "Order").replace("_age", "_weight"))
        self.watched(("Models/Order.cs", 1))
        self.replace("App/Window.cs", "return person", "new Models.Order().Weight = 1; return person")
        self.save("App/Window.cs")
        self.clean("new file", "Models/Order.cs", "App/Window.cs")
        # Changed outside, and then deleted.
        self.write("Models/Order.cs", MODEL.replace("Person", "Order").replace("_age", "_volume"))
        self.watched(("Models/Order.cs", 2))
        self.expect("changed outside: CS1061", lambda: self.errors("App/Window.cs"),
                    lambda e: e is not None and len(e) == 1 and e[0].startswith("CS1061") and "Weight" in e[0])
        (self.root / "Models/Order.cs").unlink()
        self.watched(("Models/Order.cs", 3))
        self.expect("deleted: CS0234", lambda: self.errors("App/Window.cs"),
                    lambda e: e is not None and len(e) == 1 and e[0].startswith("CS0234"))
        self.replace("App/Window.cs", "new Models.Order().Weight = 1; ", "")
        self.save("App/Window.cs")
        self.clean("back", "Models/Person.cs", "App/Window.cs")

    def leave(self):
        """A save that changes what is generated, and the end right after."""
        self.replace("Models/Person.cs", "_years;", "_winters;")
        self.replace("Models/Person.cs", "+ Years", "+ Winters")
        self.replace("App/Window.cs", "person.Years", "person.Winters")
        self.save("Models/Person.cs", "App/Window.cs")
        self.finish()

    def again(self):
        self.begin()
        self.clean("after leaving", "Models/Person.cs", "App/Window.cs", timeout=120)
        self.finish()

    def between(self):
        """Changed while no server ran."""
        for rel in ("Models/Person.cs", "App/Window.cs"):
            text = self.text[rel].replace("Winters", "Springs").replace("_winters", "_springs")
            self.write(rel, text)
        self.begin()
        self.clean("changed between", "Models/Person.cs", "App/Window.cs", timeout=120)
        self.finish()

    def undone(self):
        """The unsaved edit is the editor's own: closing without saving goes back to the disk."""
        self.begin()
        self.clean("before", "App/Window.cs", timeout=120)
        self.replace("Models/Person.cs", "_springs;", "_autumns;")
        time.sleep(1)
        self.server.notify("textDocument/didClose", {"textDocument": {"uri": self.uri("Models/Person.cs")}})
        self.clean("closed unsaved", "App/Window.cs")
        # Killed while the host generates; nothing half written may be believed afterwards.
        self.open("Models/Person.cs")
        self.replace("Models/Person.cs", "_springs;", "_nights;")
        self.replace("Models/Person.cs", "+ Springs", "+ Nights")
        self.replace("App/Window.cs", "person.Springs", "person.Nights")
        self.save("Models/Person.cs", "App/Window.cs")
        time.sleep(0.5)
        self.collect()
        self.server.kill()
        self.begin()
        self.clean("after a kill", "Models/Person.cs", "App/Window.cs", timeout=120)
        self.finish()

    def hosts_left(self):
        """No generator host may outlive its server."""
        time.sleep(3)
        if os.name == "nt":
            listing = subprocess.run(["tasklist"], capture_output=True, text=True, check=False).stdout
        else:
            listing = subprocess.run(["ps", "-eo", "args"], capture_output=True, text=True, check=False).stdout
        left = [line for line in listing.splitlines() if "rustlyn-genhost" in line and "generators.py" not in line]
        self.record("hosts left running", len(left))
        if left:
            self.problems.append(f"hosts left running: {left[:5]}")


def main():
    import argparse

    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", required=True)
    parser.add_argument("--genhost", required=True)
    parser.add_argument("--name", required=True)
    parser.add_argument("--work", required=True)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()
    work = pathlib.Path(args.work)
    if work.exists():
        shutil.rmtree(work)
    root = work / "Solution"
    for rel, text in (
        ("NuGet.config", CONFIG),
        ("Models/Models.csproj", PROJECT.replace("{items}", TOOLKIT)),
        ("Models/Person.cs", MODEL),
        ("App/App.csproj", PROJECT.replace("{items}", '<ProjectReference Include="../Models/Models.csproj" />')),
        ("App/Window.cs", USER),
    ):
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, "utf-8", newline="\n")
    subprocess.run(["dotnet", "restore", "App/App.csproj", "--nologo", "-v", "q"], cwd=root, check=True)
    args.root, args.cache, args.seed, args.project = str(root), str(work / "cache"), 1, "generators"
    args.files, args.places = 2, 2
    if os.path.exists(args.out + ".log"):
        os.remove(args.out + ".log")
    run = Generators(args)
    with open(args.out + ".full", "w", encoding="utf-8") as run.full:
        for name in ("first", "edits", "leave", "again", "between", "undone", "hosts_left"):
            run.stage_run(name, getattr(run, name))
    print(json.dumps({"problems": run.problems, "times": run.times}, indent=1), flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
