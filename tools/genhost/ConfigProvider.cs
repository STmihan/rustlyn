using System.Diagnostics.CodeAnalysis;
using System.Text;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.Diagnostics;
using Microsoft.CodeAnalysis.Text;

namespace Rustlyn.GenHost;

internal sealed class FileAdditionalText : AdditionalText
{
    private readonly string _path;
    private SourceText? _cached;

    public FileAdditionalText(string path)
    {
        _path = path;
    }

    public override string Path => _path;

    public override SourceText? GetText(CancellationToken cancellationToken = default)
    {
        if (_cached is not null)
            return _cached;
        if (!File.Exists(_path))
            return null;
        byte[] bytes = File.ReadAllBytes(_path);
        using var stream = new MemoryStream(bytes, writable: false);
        _cached = SourceText.From(stream, Encoding.UTF8, canBeEmbedded: false);
        return _cached;
    }
}

internal sealed class DictionaryAnalyzerConfigOptions : AnalyzerConfigOptions
{
    public static readonly DictionaryAnalyzerConfigOptions Empty =
        new(new Dictionary<string, string>(KeyComparer));

    private readonly Dictionary<string, string> _values;

    public DictionaryAnalyzerConfigOptions(Dictionary<string, string> values)
    {
        _values = values;
    }

    public override bool TryGetValue(string key, [NotNullWhen(true)] out string? value)
        => _values.TryGetValue(key, out value);

    public override IEnumerable<string> Keys => _values.Keys;
}

/// <summary>
/// Minimal `.globalconfig` / `.editorconfig` options provider for Roslyn source generators.
/// </summary>
internal sealed class SimpleAnalyzerConfigOptionsProvider : AnalyzerConfigOptionsProvider
{
    private readonly DictionaryAnalyzerConfigOptions _globalOptions;

    public SimpleAnalyzerConfigOptionsProvider(IEnumerable<string> configFiles)
    {
        var global = new Dictionary<string, string>(AnalyzerConfigOptions.KeyComparer);
        foreach (string rawPath in configFiles)
        {
            if (string.IsNullOrWhiteSpace(rawPath) || !File.Exists(rawPath))
                continue;
            try
            {
                bool inGlobalSection = true;
                foreach (string rawLine in File.ReadLines(rawPath))
                {
                    string line = rawLine.Trim();
                    if (line.Length == 0 || line[0] == '#' || line[0] == ';')
                        continue;
                    if (line[0] == '[' && line[^1] == ']')
                    {
                        string section = line[1..^1].Trim();
                        inGlobalSection = section is "*" or "**" or "*.cs" or "**.cs";
                        continue;
                    }
                    int eq = line.IndexOf('=');
                    if (eq <= 0)
                        continue;
                    string key = line[..eq].Trim();
                    string val = line[(eq + 1)..].Trim();
                    if (key.Equals("is_global", StringComparison.OrdinalIgnoreCase)
                        || key.Equals("global_level", StringComparison.OrdinalIgnoreCase)
                        || key.Equals("root", StringComparison.OrdinalIgnoreCase))
                    {
                        continue;
                    }
                    if (inGlobalSection)
                    {
                        global[key] = val;
                    }
                }
            }
            catch
            {
                // Ignore malformed config files; never fail generation over them.
            }
        }
        _globalOptions = new DictionaryAnalyzerConfigOptions(global);
    }

    public override AnalyzerConfigOptions GlobalOptions => _globalOptions;

    public override AnalyzerConfigOptions GetOptions(SyntaxTree tree) => _globalOptions;

    public override AnalyzerConfigOptions GetOptions(AdditionalText textFile) => _globalOptions;
}
