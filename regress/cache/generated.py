"""3.6: is the code of source generators kept on disk that of the sources as they are?

Needs LAB with bin-C, src-C (its tools/genhost is built here), and the .NET SDK.
The generator writes for every class with [AutoTag] a constant `Has<n>`, n the
number of its members: `Use.cs` names Has1 to Has4, and only the right one is there.
"""
import re
import shutil
import subprocess
import sys
import time

from lab import LAB, Server, finish, fresh, lab, say
from scenarios import git, put

TOOL = LAB / "t" / "gen-tool"
HOST = LAB / "src-C" / "tools" / "genhost"
GENERATOR = """using System.Linq;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp.Syntax;

[Generator(LanguageNames.CSharp)]
public sealed class CountGenerator : IIncrementalGenerator
{
    public void Initialize(IncrementalGeneratorInitializationContext context)
    {
        var classes = context.SyntaxProvider.CreateSyntaxProvider(
            static (node, _) => node is ClassDeclarationSyntax c && c.AttributeLists.Count > 0,
            static (ctx, _) => { var c = (ClassDeclarationSyntax)ctx.Node; return (c.Identifier.ValueText, c.Members.Count); });
        context.RegisterSourceOutput(classes, static (spc, found) =>
            spc.AddSource(found.Item1 + ".Count.g.cs", "public partial class " + found.Item1 + " { public const int Has" + found.Item2 + " = " + found.Item2 + "; }"));
    }
}
"""


def build():
    put(TOOL / "Tool.csproj", """<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>netstandard2.0</TargetFramework><LangVersion>latest</LangVersion></PropertyGroup>
<ItemGroup><PackageReference Include="Microsoft.CodeAnalysis.CSharp" Version="4.14.0" PrivateAssets="all" /></ItemGroup></Project>""")
    put(TOOL / "NuGet.config", (HOST / "NuGet.config").read_text())
    put(TOOL / "Count.cs", GENERATOR)
    for folder in (TOOL, HOST):
        run = subprocess.run(["dotnet", "build", "-c", "Release", "-v", "q", "--nologo"], cwd=folder, capture_output=True, text=True)
        assert run.returncode == 0, run.stdout[-2000:]
    return TOOL / "bin" / "Release" / "netstandard2.0" / "Tool.dll"


def klass(name, members):
    return f"[AutoTag]\npublic partial class {name}\n{{\n" + "".join(f"    public int M{at};\n" for at in range(members)) + "}\n"


def project(name, dll, unity=False):
    root = fresh(name)
    code = root / "Assets" if unity else root
    if unity:
        put(root / "ProjectSettings" / "ProjectVersion.txt", "m_EditorVersion: 2022.3.1f1\n")
        listed = "".join(f'"Assets/{one}.cs"\n' for one in ("Attr", "Foo", "Bar", "Use"))
        put(root / "Library" / "Bee" / "artifacts" / "1.dag" / "Assembly-CSharp.rsp",
            '-target:library\n-out:"Library/Bee/artifacts/1.dag/Assembly-CSharp.dll"\n-define:UNITY_EDITOR\n-langversion:9.0\n'
            f'-analyzer:"{dll.as_posix()}"\n' + listed)
    else:
        put(root / "App.csproj", f"""<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>net8.0</TargetFramework></PropertyGroup>
<ItemGroup><Analyzer Include="{dll}" /></ItemGroup></Project>""")
    put(code / "Attr.cs", "public sealed class AutoTagAttribute : System.Attribute { }\n")
    put(code / "Foo.cs", klass("Foo", 1))
    put(code / "Bar.cs", klass("Bar", 1))
    put(code / "Use.cs", "public class Use\n{\n" + "".join(f"    int {one}{at} = {one}.Has{at};\n" for one in ("Foo", "Bar") for at in (1, 2, 3, 4)) + "}\n")
    return root, code


def missing(errors):
    """What is there of each class, from the errors about what is not: `Foo=1 Bar=2`."""
    gone = set(re.findall(r"'(Foo|Bar)'[^']*'(Has\d)'", errors.replace("\\'", "'")))
    if "'Bar' does not exist" in errors or "CS0103" in errors:
        gone |= {("Bar", f"Has{at}") for at in (1, 2, 3, 4)}
    out = []
    for one in ("Foo", "Bar"):
        there = [str(at) for at in (1, 2, 3, 4) if (one, f"Has{at}") not in gone]
        out.append(f"{one}={','.join(there) or 'none'}")
    return " ".join(out)


def by_session(root):
    """What a session without a server makes of what is on the disk, with a new cache."""
    out = LAB / "t" / "gen-dump.txt"
    lab("C", "dump", root, fresh("gen-session"), out)
    return missing(next((line for line in out.read_text(encoding="utf-8").splitlines() if line.startswith("diagnostics Use.cs")), ""))


class Host(Server):
    def __init__(self, root, base, version="C", host=True):
        self.code = root / "Assets" if (root / "Assets").exists() else root
        dll = HOST / "bin" / "Release" / "net8.0" / "rustlyn-genhost.dll"
        super().__init__(version, root, base, "--genhost", dll if host else LAB / "no-such-host")
        if "loaded warm" in str(self.ready()):
            # Until the files are looked at the answers are those of last time.
            self.wait("verified", 20)
        self.open(self.code / "Use.cs")

    def sees(self, wanted, timeout=25):
        end = time.time() + timeout
        while True:
            found = missing(str(self.diagnostics(self.code / "Use.cs")))
            if found == wanted or time.time() > end:
                return found
            time.sleep(0.3)


def run(kind, dll):
    unity = kind == "unity"
    item = "3.6"
    base = fresh(f"gen-{kind}-base")
    root, code = project(f"gen-{kind}", dll, unity)
    ours = root / ("Library/Rustlyn/Generated/Assembly-CSharp" if unity else "obj/.rustlyn/generated/App")
    stamp = ours / ".rustlyn-stamp"
    away = LAB / "t" / "Bar.away"
    away.unlink(missing_ok=True)

    def server(name, wanted, act=None, host=True):
        one = Host(root, base, host=host)
        found = one.sees(wanted)
        end = time.time() + 10
        while host and not stamp.exists() and time.time() < end:
            time.sleep(0.1)
        extra = act(one) if act else ""
        one.saved(6)
        one.stop()
        ran = [line for line in one.log if "genhost" in line or "stamp" in line][-3:]
        say(item, f"{kind}: {name}, by the server", found == wanted, f"{found}, wanted {wanted} {extra} {ran if found != wanted else ''}")

    def session(name, *wanted):
        found = by_session(root)
        say(item, f"{kind}: {name}, by a session", found in wanted, f"{found}, wanted {' or '.join(wanted)}")

    nothing = "Foo=none Bar=none"
    session("nothing generated yet", nothing)
    server("from nothing", "Foo=1 Bar=1")
    session("just generated", "Foo=1 Bar=1")
    if not unity:
        # The server of before, with a cache of its own: what it does without its host.
        far = LAB / "t" / "gen-before"
        shutil.rmtree(far, ignore_errors=True)
        for name, host, members in (("with a host", True, 1), ("no host any more, and a source changed", False, 2)):
            put(code / "Foo.cs", klass("Foo", members))
            one = Host(root, base, version="B", host=host)
            found = one.sees(f"Foo={members} Bar=1", 12)
            one.saved(6)
            one.stop()
            say(item, f"{kind}: {name}, by the server of B", None, found)
        put(code / "Foo.cs", klass("Foo", 1))
    put(code / "Foo.cs", klass("Foo", 2))
    session("a source newer than the stamp", nothing)
    server("a source changed while it was away", "Foo=2 Bar=1")
    session("generated again", "Foo=2 Bar=1")
    text = stamp.read_text()
    stamp.unlink()
    session("no stamp", nothing)
    put(stamp, text[:10])
    session("half a stamp", nothing)
    server("half a stamp", "Foo=2 Bar=1")

    made = next(ours.rglob("Bar.Count.g.cs"))
    kept = made.read_text()
    made.unlink()
    session("one generated file deleted, the stamp left", nothing)
    server("one generated file deleted, the stamp left", "Foo=2 Bar=1")
    if not made.exists():
        put(made, kept)
    whole = next(ours.rglob("Foo.Count.g.cs"))
    kept = whole.read_text()
    put(whole, "")
    server("one generated file cut to nothing, the stamp left", "Foo=2 Bar=1")
    put(whole, kept)

    (code / "Bar.cs").rename(away)
    session("a source deleted", nothing)
    server("a source deleted", "Foo=2 Bar=none")
    session("a source deleted and generated again", "Foo=2 Bar=none")
    away.rename(code / "Bar.cs")
    server("the source is back", "Foo=2 Bar=1")
    server("no host any more", "Foo=2 Bar=1", host=False)
    put(code / "Foo.cs", klass("Foo", 3))
    server("no host any more, and a source changed", nothing, host=False)
    server("the host is back", "Foo=3 Bar=1")

    # Two files change, the client tells of one: it does not watch files.
    def two(one):
        # The first change loads the assembly whole; what is loaded is then kept up to date by files.
        put(code / "Foo.cs", klass("Foo", 2))
        one.save(code / "Foo.cs")
        one.sees("Foo=2 Bar=1", 12)
        time.sleep(1)
        put(code / "Foo.cs", klass("Foo", 4))
        put(code / "Bar.cs", klass("Bar", 2))
        one.save(code / "Foo.cs")
        return f"| two files changed, one told of: {one.sees('Foo=4 Bar=2', 12)}"

    server("told of one change of two", "Foo=3 Bar=1", two)
    session("after that", "Foo=4 Bar=2", nothing)
    server("after that and a restart", "Foo=4 Bar=2")
    put(code / "Bar.cs", klass("Bar", 2) + "\n")
    server("after Bar changed once more", "Foo=4 Bar=2")

    # Branches, back and forth.
    put(root / ".gitignore", "obj/\nLibrary/\nTemp/\n")
    git(root, "init", "-q", "-b", "one")
    put(code / "Foo.cs", klass("Foo", 1))
    git(root, "add", ".gitignore", *(str((code / f"{name}.cs").relative_to(root)) for name in ("Attr", "Foo", "Bar", "Use")))
    git(root, "commit", "-qm", "one")
    git(root, "checkout", "-q", "-b", "two")
    put(code / "Foo.cs", klass("Foo", 3))
    put(code / "Bar.cs", klass("Bar", 3))
    git(root, "commit", "-qm", "two", "--", str((code / "Foo.cs").relative_to(root)), str((code / "Bar.cs").relative_to(root)))
    wanted = {"one": "Foo=1 Bar=2", "two": "Foo=3 Bar=3"}
    bad = []
    for at in range(8):
        branch = "one" if at % 2 == 0 else "two"
        git(root, "checkout", "-q", branch)
        found = by_session(root)
        if found not in (nothing, wanted[branch]):
            bad.append(("session", at, found))
        one = Host(root, base)
        found = one.sees(wanted[branch])
        if found != wanted[branch]:
            bad.append(("server", at, found))
        one.stop()
        found = by_session(root)
        if found not in (nothing, wanted[branch]):
            bad.append(("session after", at, found))
    say(item, f"{kind}: branches back and forth, the server away", not bad, f"8 switches, wrong: {bad}")
    one = Host(root, base)
    one.sees(wanted["two"])
    bad = []
    for at in range(12):
        branch = "one" if at % 2 == 0 else "two"
        git(root, "checkout", "-q", branch)
        one.watched((code / "Foo.cs", 2), (code / "Bar.cs", 2))
        if at % 3 == 0:
            continue
        found = one.sees(wanted[branch], 15)
        if found != wanted[branch]:
            bad.append((at, found))
    one.stop()
    say(item, f"{kind}: branches back and forth, the server running", not bad, f"12 switches, wrong: {bad}")
    session("after the branches", wanted["two"], nothing)

    # The host dies in the middle: no stamp may be left on what is not whole.
    bad = []
    for at in range(10):
        members = 1 + at % 4
        put(code / "Foo.cs", klass("Foo", members))
        one = Host(root, base)
        time.sleep(0.15 * at)
        one.kill()
        time.sleep(0.5)
        found = by_session(root)
        if found not in (nothing, f"Foo={members} Bar=3"):
            bad.append((at, found))
    say(item, f"{kind}: the server killed while it generates", not bad, f"10 times, wrong: {bad}")

    if unity:
        put(code / "Foo.cs", klass("Foo", 1))
        put(code / "Bar.cs", klass("Bar", 1))
        shutil.rmtree(root / "Library" / "Rustlyn")
        units = root / "Temp" / "GeneratedCode" / "Assembly-CSharp" / "Tool" / "CountGenerator"
        left = "public partial class {0} {{ public const int Has{1} = {1}; }}\n"
        for name in ("Foo", "Bar"):
            put(units / f"{name}.Count.g.cs", left.format(name, 1))
        session("left by Unity", "Foo=1 Bar=1")
        put(units.parents[1] / ".rustlyn-stamp", "0123456789abcdef0123456789abcdef")
        session("left by an older server", nothing)
        for name in ("Foo", "Bar"):
            put(units / f"{name}.Count.g.cs", left.format(name, 2))
        server("left by an older server, and stale", "Foo=1 Bar=1")
        session("both places, ours fresh", "Foo=1 Bar=1")


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    dll = build()
    for kind in sys.argv[1:] or ["sdk", "unity"]:
        try:
            run(kind, dll)
        except Exception as error:
            import traceback

            traceback.print_exc(file=sys.stdout)
            say("harness", kind, False, repr(error))
    finish()
