using System.Diagnostics;
using System.Text;
using System.Text.Json;

namespace Rustlyn.GenHost;

internal static class Program
{
    private static readonly JsonSerializerOptions JsonOptions = new()
    {
        PropertyNameCaseInsensitive = true,
        WriteIndented = false
    };

    public static int Main(string[] args)
    {
        Console.InputEncoding = new UTF8Encoding(encoderShouldEmitUTF8Identifier: false);
        Console.OutputEncoding = new UTF8Encoding(encoderShouldEmitUTF8Identifier: false);

        int? parentPid = ParseParentPid(args);
        if (parentPid is int pid)
        {
            StartParentWatchdog(pid);
        }

        var host = new GeneratorHost();
        try
        {
            string? line;
            while ((line = Console.In.ReadLine()) is not null)
            {
                if (string.IsNullOrWhiteSpace(line))
                    continue;

                RequestMessage? request;
                try
                {
                    request = JsonSerializer.Deserialize<RequestMessage>(line, JsonOptions);
                }
                catch (Exception ex)
                {
                    var err = new ResponseMessage
                    {
                        Id = 0,
                        Ok = false,
                        Error = $"invalid JSON request: {ex.Message}"
                    };
                    WriteResponse(err);
                    continue;
                }

                if (request is null)
                    continue;

                ResponseMessage response = host.Handle(request);
                WriteResponse(response);

                if (string.Equals(request.Cmd, "shutdown", StringComparison.Ordinal))
                    break;
            }
        }
        finally
        {
            host.UnloadAll();
        }

        return 0;
    }

    private static void WriteResponse(ResponseMessage response)
    {
        string json = JsonSerializer.Serialize(response, JsonOptions);
        Console.Out.WriteLine(json);
        Console.Out.Flush();
    }

    private static int? ParseParentPid(string[] args)
    {
        for (int i = 0; i < args.Length; i++)
        {
            if (args[i] == "--parent-pid" && i + 1 < args.Length && int.TryParse(args[i + 1], out int pid))
                return pid;
            if (args[i].StartsWith("--parent-pid=", StringComparison.Ordinal)
                && int.TryParse(args[i]["--parent-pid=".Length..], out int eqPid))
                return eqPid;
        }
        return null;
    }

    private static void StartParentWatchdog(int parentPid)
    {
        var thread = new Thread(() =>
        {
            try
            {
                using Process parent = Process.GetProcessById(parentPid);
                parent.WaitForExit();
            }
            catch
            {
                // Parent already exited or inaccessible.
            }
            Console.Error.WriteLine($"[rustlyn-genhost] parent PID {parentPid} exited; shutting down");
            Environment.Exit(0);
        })
        {
            IsBackground = true,
            Name = "parent-pid-watchdog"
        };
        thread.Start();
    }
}
