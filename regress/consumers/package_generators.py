"""Generators that packages bring, one build of them for each version of Roslyn: which are run?

    python package_generators.py EXE GENHOST WORK

A package has its generator in `analyzers/dotnet/roslyn4.0/cs`, `roslyn4.4/cs` and so on, and
MSBuild gives the compiler the newest it can load. The errors of a correct project have to be none.
"""

import pathlib
import shutil
import subprocess
import sys
import time

import generators
from lspclient import FULL_CAPS

CASES = {
    "System.Text.Json": (
        '<PackageReference Include="System.Text.Json" Version="8.0.5" />',
        """using System.Text.Json.Serialization;
namespace Models;
public class Item { public int Id { get; set; } public string Name { get; set; } = ""; }
[JsonSerializable(typeof(Item))]
public partial class ItemContext : JsonSerializerContext { }
public static class Use { public static string Write(Item item) => System.Text.Json.JsonSerializer.Serialize(item, ItemContext.Default.Item); }
""",
    ),
    "Logging": (
        '<PackageReference Include="Microsoft.Extensions.Logging.Abstractions" Version="8.0.2" />',
        """using Microsoft.Extensions.Logging;
namespace Models;
public static partial class Log
{
    [LoggerMessage(EventId = 1, Level = LogLevel.Information, Message = "Hello {name}")]
    public static partial void Hello(ILogger logger, string name);
}
public static class Uses { public static void Say(ILogger logger) { Log.Hello(logger, "me"); } }
""",
    ),
    # Another `Log`, reached by a `using`, as Serilog's is.
    "TwoLogs": (
        '<PackageReference Include="Microsoft.Extensions.Logging.Abstractions" Version="8.0.2" />',
        """using Vendor;
using Microsoft.Extensions.Logging;
namespace Vendor { public static class Log { public static void Information(string text) { } } }
namespace Models
{
    public static partial class Log
    {
        [LoggerMessage(EventId = 1, Level = LogLevel.Information, Message = "Hello {name}")]
        public static partial void Hello(ILogger logger, string name);
    }
}
namespace App { class Program { void Run() { Log.Information("started"); } } }
""",
    ),
    "TwoLogsFileScoped": (
        '<PackageReference Include="Microsoft.Extensions.Logging.Abstractions" Version="8.0.2" />',
        """using Microsoft.Extensions.Logging;
namespace Models;
public static partial class Log
{
    [LoggerMessage(EventId = 1, Level = LogLevel.Information, Message = "Hello {name}")]
    public static partial void Hello(ILogger logger, string name);
}
""",
        """using Vendor;
namespace App { class Program { void Run() { Log.Information("started"); } } }
namespace Vendor { public static class Log { public static void Information(string text) { } } }
""",
    ),
    "Mvvm": (generators.TOOLKIT, generators.MODEL),
}


class Args:
    pass


def main():
    exe, host, work = sys.argv[1:4]
    bad = 0
    for name, (package, source, *other) in CASES.items():
        if len(sys.argv) > 4 and name not in sys.argv[4:]:
            continue
        folder = pathlib.Path(work) / name
        shutil.rmtree(folder, ignore_errors=True)
        root = folder / "P"
        root.mkdir(parents=True)
        (root / "NuGet.config").write_text(generators.CONFIG, "utf-8")
        (root / "Models.csproj").write_text(generators.PROJECT.replace("{items}", package), "utf-8")
        (root / "Source.cs").write_text(source, "utf-8", newline="\n")
        (root / "Other.cs").write_text(other[0] if other else "", "utf-8", newline="\n")
        build = subprocess.run(["dotnet", "build", "--nologo", "-v", "q"], cwd=root, capture_output=True, text=True, check=False)
        args = Args()
        args.exe, args.genhost, args.name, args.root, args.cache = exe, host, name, str(root), str(folder / "cache")
        args.seed, args.project, args.files, args.places, args.out = 1, name, 1, 1, str(folder / "o.json")
        run = generators.Generators(args)
        run.stage = name
        run.start(FULL_CAPS)
        run.server.wait_quiescent()
        run.open("Source.cs")
        run.open("Other.cs")
        end = time.monotonic() + 40
        while time.monotonic() < end and not run.server.log_count("genhost loadAssembly 'Models'"):
            time.sleep(0.2)
        time.sleep(4)
        found = run.errors("Source.cs") + run.errors("Other.cs")
        bad += bool(found) and build.returncode == 0
        print(f"{name}: dotnet build exit {build.returncode}; errors of the server: {found}")
        for line in run.server.log_lines:
            if "generated," in line or "warn" in line.lower():
                print("   ", line[:300])
        place = root / "obj" / ".rustlyn" / "generated"
        if place.exists():
            for path in sorted(place.rglob("*.cs")):
                print("    ", path.relative_to(place).as_posix(), path.stat().st_size)
        run.server.shutdown()
    return int(bad > 0)


if __name__ == "__main__":
    sys.exit(main())
