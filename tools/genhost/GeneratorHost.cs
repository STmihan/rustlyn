using System.Collections.Concurrent;
using System.Collections.Immutable;
using System.Diagnostics;
using System.Security.Cryptography;
using System.Text;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;
using Microsoft.CodeAnalysis.Text;

namespace Rustlyn.GenHost;

/// <summary>
/// Manages loaded Roslyn compilations, CSharpGeneratorDrivers, and content-diffed
/// output directories for one or more C# assemblies.
/// </summary>
internal sealed class GeneratorHost
{
    private static readonly UTF8Encoding Utf8NoBom = new(encoderShouldEmitUTF8Identifier: false);
    private static readonly StringComparer PathComparer =
        OperatingSystem.IsWindows() ? StringComparer.OrdinalIgnoreCase : StringComparer.Ordinal;

    private readonly MetadataCache _metadataCache = new();
    private readonly Dictionary<string, LoadedAssembly> _assemblies = new(StringComparer.OrdinalIgnoreCase);

    private sealed class LoadedAssembly
    {
        public required string Name { get; init; }
        public required string OutputDir { get; init; }
        public required CSharpParseOptions ParseOptions { get; init; }
        public required CSharpCompilation Compilation { get; set; }
        public required GeneratorDriver Driver { get; set; }
        public required Dictionary<string, SyntaxTree> TreesByPath { get; init; }
        public required List<NonLockingAnalyzerLoadContext> Contexts { get; init; }
        public required Dictionary<string, byte[]> FileHashes { get; init; }
    }

    public ResponseMessage Handle(RequestMessage req)
    {
        var sw = Stopwatch.StartNew();
        try
        {
            return req.Cmd switch
            {
                "loadAssembly" => LoadAssembly(req, sw),
                "updateFiles" => UpdateFiles(req, sw),
                "unloadAssembly" => UnloadAssembly(req, sw),
                "shutdown" => new ResponseMessage
                {
                    Id = req.Id,
                    Ok = true,
                    ElapsedMs = sw.ElapsedMilliseconds
                },
                _ => ErrorResponse(req.Id, $"unknown command: '{req.Cmd}'", sw)
            };
        }
        catch (Exception ex)
        {
            return ErrorResponse(req.Id, ex.ToString(), sw);
        }
    }

    private ResponseMessage LoadAssembly(RequestMessage req, Stopwatch sw)
    {
        if (string.IsNullOrWhiteSpace(req.Assembly))
            return ErrorResponse(req.Id, "missing 'assembly'", sw);
        if (string.IsNullOrWhiteSpace(req.OutputDir))
            return ErrorResponse(req.Id, "missing 'outputDir'", sw);

        string assemblyName = req.Assembly;
        string outputDir = Path.GetFullPath(req.OutputDir);
        var warnings = new List<string>();

        // Replace any previously loaded state for this assembly.
        UnloadInternal(assemblyName);

        var loaded = AnalyzerLoader.Load(req.Analyzers ?? [], warnings);
        if (loaded.Generators.Count == 0)
        {
            // No source generators in this assembly: remove any stale generated `.cs` files.
            var staleRemoved = RemoveAllGeneratedCsFiles(outputDir);
            return new ResponseMessage
            {
                Id = req.Id,
                Ok = true,
                GeneratedCount = 0,
                Changed = staleRemoved.Count > 0,
                RemovedFiles = staleRemoved,
                ElapsedMs = sw.ElapsedMilliseconds,
                Warnings = warnings
            };
        }

        var parseOptions = BuildParseOptions(req.LangVersion, req.Defines);
        var nullableOptions = ParseNullableOptions(req.Nullable);
        var compilationOptions = new CSharpCompilationOptions(
            OutputKind.DynamicallyLinkedLibrary,
            allowUnsafe: true,
            nullableContextOptions: nullableOptions);

        // Parse source files in parallel.
        var sourcePaths = (req.Sources ?? [])
            .Where(p => !string.IsNullOrWhiteSpace(p))
            .Select(Path.GetFullPath)
            .Distinct(PathComparer)
            .ToList();

        var parsedTrees = new ConcurrentBag<(string Path, SyntaxTree Tree)>();
        Parallel.ForEach(sourcePaths, path =>
        {
            if (!File.Exists(path))
                return;
            try
            {
                SyntaxTree tree = ParseFile(path, parseOptions);
                parsedTrees.Add((path, tree));
            }
            catch (Exception ex)
            {
                lock (warnings) warnings.Add($"failed to parse '{path}': {ex.Message}");
            }
        });

        var treesByPath = new Dictionary<string, SyntaxTree>(PathComparer);
        foreach (var (path, tree) in parsedTrees)
        {
            treesByPath[path] = tree;
        }

        // Load shared MetadataReferences in parallel.
        var refPaths = (req.References ?? [])
            .Where(p => !string.IsNullOrWhiteSpace(p))
            .Distinct(PathComparer)
            .ToList();
        var refsBag = new ConcurrentBag<MetadataReference>();
        Parallel.ForEach(refPaths, refPath =>
        {
            var meta = _metadataCache.GetOrLoad(refPath, warnings);
            if (meta is not null)
                refsBag.Add(meta);
        });

        var compilation = CSharpCompilation.Create(
            assemblyName,
            treesByPath.Values,
            refsBag,
            compilationOptions);

        var additionalTexts = (req.AdditionalFiles ?? [])
            .Where(p => !string.IsNullOrWhiteSpace(p) && File.Exists(p))
            .Select(p => (AdditionalText)new FileAdditionalText(Path.GetFullPath(p)))
            .ToImmutableArray();

        var optionsProvider = new SimpleAnalyzerConfigOptionsProvider(req.AnalyzerConfigFiles ?? []);

        GeneratorDriver driver = CSharpGeneratorDriver.Create(
            generators: loaded.Generators.ToImmutableArray(),
            additionalTexts: additionalTexts,
            parseOptions: parseOptions,
            optionsProvider: optionsProvider);

        driver = driver.RunGenerators(compilation);

        // Seed existing on-disk hashes so warm runs only touch files whose bytes actually changed.
        var existingHashes = LoadExistingOutputHashes(outputDir);
        var sync = SyncGeneratedOutputs(outputDir, driver.GetRunResult(), existingHashes, warnings);

        _assemblies[assemblyName] = new LoadedAssembly
        {
            Name = assemblyName,
            OutputDir = outputDir,
            ParseOptions = parseOptions,
            Compilation = compilation,
            Driver = driver,
            TreesByPath = treesByPath,
            Contexts = loaded.Contexts,
            FileHashes = existingHashes
        };

        return new ResponseMessage
        {
            Id = req.Id,
            Ok = true,
            GeneratedCount = sync.GeneratedCount,
            Changed = sync.ChangedFiles.Count > 0 || sync.RemovedFiles.Count > 0,
            ChangedFiles = sync.ChangedFiles,
            RemovedFiles = sync.RemovedFiles,
            ElapsedMs = sw.ElapsedMilliseconds,
            Warnings = warnings
        };
    }

    private ResponseMessage UpdateFiles(RequestMessage req, Stopwatch sw)
    {
        if (string.IsNullOrWhiteSpace(req.Assembly))
            return ErrorResponse(req.Id, "missing 'assembly'", sw);

        if (!_assemblies.TryGetValue(req.Assembly, out var loaded))
            return ErrorResponse(req.Id, $"assembly '{req.Assembly}' is not loaded", sw);

        var warnings = new List<string>();
        var compilation = loaded.Compilation;

        // 1. Remove deleted syntax trees.
        var toRemove = new List<SyntaxTree>();
        foreach (string rawPath in req.Removed ?? [])
        {
            if (string.IsNullOrWhiteSpace(rawPath))
                continue;
            string fullPath = Path.GetFullPath(rawPath);
            if (loaded.TreesByPath.Remove(fullPath, out var oldTree))
            {
                toRemove.Add(oldTree);
            }
        }
        if (toRemove.Count > 0)
        {
            compilation = compilation.RemoveSyntaxTrees(toRemove);
        }

        // 2. Deduplicate changed entries (last-write-wins) so a repeated new
        //    path is only added once instead of calling ReplaceSyntaxTree early.
        var dedupedChanged = new Dictionary<string, ChangedFile>(PathComparer);
        foreach (ChangedFile item in req.Changed ?? [])
        {
            if (string.IsNullOrWhiteSpace(item.Path))
                continue;
            dedupedChanged[Path.GetFullPath(item.Path)] = item;
        }

        // 3. Add or replace changed syntax trees.
        var toAdd = new List<SyntaxTree>();
        foreach (var (fullPath, item) in dedupedChanged)
        {
            SyntaxTree? newTree;
            try
            {
                if (item.Text is not null)
                {
                    newTree = CSharpSyntaxTree.ParseText(
                        SourceText.From(item.Text, Encoding.UTF8),
                        loaded.ParseOptions,
                        fullPath);
                }
                else if (File.Exists(fullPath))
                {
                    newTree = ParseFile(fullPath, loaded.ParseOptions);
                }
                else
                {
                    // File disappeared from disk -> treat as removed.
                    if (loaded.TreesByPath.Remove(fullPath, out var gone))
                        compilation = compilation.RemoveSyntaxTrees(gone);
                    continue;
                }
            }
            catch (Exception ex)
            {
                warnings.Add($"failed to parse '{fullPath}': {ex.Message}");
                continue;
            }

            if (loaded.TreesByPath.TryGetValue(fullPath, out var prevTree))
            {
                compilation = compilation.ReplaceSyntaxTree(prevTree, newTree);
                loaded.TreesByPath[fullPath] = newTree;
            }
            else
            {
                toAdd.Add(newTree);
                loaded.TreesByPath[fullPath] = newTree;
            }
        }
        if (toAdd.Count > 0)
        {
            compilation = compilation.AddSyntaxTrees(toAdd);
        }

        loaded.Compilation = compilation;
        loaded.Driver = loaded.Driver.RunGenerators(compilation);

        var sync = SyncGeneratedOutputs(
            loaded.OutputDir,
            loaded.Driver.GetRunResult(),
            loaded.FileHashes,
            warnings);

        return new ResponseMessage
        {
            Id = req.Id,
            Ok = true,
            GeneratedCount = sync.GeneratedCount,
            Changed = sync.ChangedFiles.Count > 0 || sync.RemovedFiles.Count > 0,
            ChangedFiles = sync.ChangedFiles,
            RemovedFiles = sync.RemovedFiles,
            ElapsedMs = sw.ElapsedMilliseconds,
            Warnings = warnings
        };
    }

    private ResponseMessage UnloadAssembly(RequestMessage req, Stopwatch sw)
    {
        if (string.IsNullOrWhiteSpace(req.Assembly))
            return ErrorResponse(req.Id, "missing 'assembly'", sw);

        UnloadInternal(req.Assembly);
        return new ResponseMessage
        {
            Id = req.Id,
            Ok = true,
            ElapsedMs = sw.ElapsedMilliseconds
        };
    }

    private void UnloadInternal(string assemblyName)
    {
        if (!_assemblies.Remove(assemblyName, out var loaded))
            return;

        foreach (var ctx in loaded.Contexts)
        {
            try { ctx.Unload(); } catch { }
        }
    }

    public void UnloadAll()
    {
        foreach (string key in _assemblies.Keys.ToList())
        {
            UnloadInternal(key);
        }
    }

    private readonly record struct SyncResult(
        int GeneratedCount,
        List<string> ChangedFiles,
        List<string> RemovedFiles);

    private static SyncResult SyncGeneratedOutputs(
        string outputDir,
        GeneratorDriverRunResult runResult,
        Dictionary<string, byte[]> fileHashes,
        List<string> warnings)
    {
        var emitted = new Dictionary<string, byte[]>(PathComparer);
        var emittedBytes = new Dictionary<string, byte[]>(PathComparer);
        int generatedCount = 0;

        foreach (GeneratorRunResult result in runResult.Results)
        {
            if (result.Exception is not null)
            {
                warnings.Add(
                    $"generator '{GeneratorShortName(result.Generator)}' threw {result.Exception.GetType().Name}: {result.Exception.Message}");
            }

            string genDir = SanitizeSegment(GeneratorShortName(result.Generator));
            foreach (GeneratedSourceResult src in result.GeneratedSources)
            {
                string hintFile = SanitizeHintName(src.HintName);
                string relPath = Path.Combine(genDir, hintFile);
                // Disambiguate rare hint-name collisions within the same generator.
                if (emitted.ContainsKey(relPath))
                {
                    string stem = Path.GetFileNameWithoutExtension(hintFile);
                    string ext = Path.GetExtension(hintFile);
                    int suffix = 2;
                    while (emitted.ContainsKey(relPath))
                    {
                        relPath = Path.Combine(genDir, $"{stem}_{suffix}{ext}");
                        suffix++;
                    }
                }

                byte[] contentBytes = Utf8NoBom.GetBytes(src.SourceText.ToString());
                byte[] hash = SHA256.HashData(contentBytes);
                emitted[relPath] = hash;
                emittedBytes[relPath] = contentBytes;
                generatedCount++;
            }
        }

        var changedFiles = new List<string>();
        foreach (var (relPath, hash) in emitted)
        {
            if (fileHashes.TryGetValue(relPath, out var existingHash)
                && existingHash.AsSpan().SequenceEqual(hash))
            {
                continue;
            }

            string fullPath = Path.Combine(outputDir, relPath);
            string? parent = Path.GetDirectoryName(fullPath);
            if (!string.IsNullOrEmpty(parent))
                Directory.CreateDirectory(parent);

            WriteFileAtomic(fullPath, emittedBytes[relPath]);
            fileHashes[relPath] = hash;
            changedFiles.Add(relPath.Replace('\\', '/'));
        }

        var removedFiles = new List<string>();
        foreach (string relPath in fileHashes.Keys.ToList())
        {
            if (emitted.ContainsKey(relPath))
                continue;

            string fullPath = Path.Combine(outputDir, relPath);
            try
            {
                if (File.Exists(fullPath))
                    File.Delete(fullPath);
            }
            catch (Exception ex)
            {
                warnings.Add($"failed to remove stale generated file '{relPath}': {ex.Message}");
            }
            fileHashes.Remove(relPath);
            removedFiles.Add(relPath.Replace('\\', '/'));
        }

        return new SyncResult(generatedCount, changedFiles, removedFiles);
    }

    private static void WriteFileAtomic(string fullPath, byte[] bytes)
    {
        string dir = Path.GetDirectoryName(fullPath) ?? ".";
        string tmpPath = Path.Combine(
            dir,
            $".{Path.GetFileName(fullPath)}.{Environment.ProcessId}.{Guid.NewGuid():N}.tmp");
        try
        {
            File.WriteAllBytes(tmpPath, bytes);
            File.Move(tmpPath, fullPath, overwrite: true);
        }
        catch
        {
            try
            {
                if (File.Exists(tmpPath))
                    File.Delete(tmpPath);
            }
            catch
            {
                // Ignore best-effort cleanup failure.
            }
            throw;
        }
    }

    private static Dictionary<string, byte[]> LoadExistingOutputHashes(string outputDir)
    {
        var hashes = new Dictionary<string, byte[]>(PathComparer);
        if (!Directory.Exists(outputDir))
            return hashes;

        foreach (string file in Directory.EnumerateFiles(outputDir, "*.cs", SearchOption.AllDirectories))
        {
            try
            {
                string rel = Path.GetRelativePath(outputDir, file);
                hashes[rel] = SHA256.HashData(File.ReadAllBytes(file));
            }
            catch
            {
                // Ignore unreadable files; they will be rewritten if emitted.
            }
        }
        return hashes;
    }

    private static List<string> RemoveAllGeneratedCsFiles(string outputDir)
    {
        var removed = new List<string>();
        if (!Directory.Exists(outputDir))
            return removed;

        foreach (string file in Directory.EnumerateFiles(outputDir, "*.cs", SearchOption.AllDirectories))
        {
            try
            {
                string rel = Path.GetRelativePath(outputDir, file).Replace('\\', '/');
                File.Delete(file);
                removed.Add(rel);
            }
            catch
            {
                // Best effort cleanup.
            }
        }
        return removed;
    }

    private static SyntaxTree ParseFile(string path, CSharpParseOptions options)
    {
        byte[] bytes = File.ReadAllBytes(path);
        using var stream = new MemoryStream(bytes, writable: false);
        var sourceText = SourceText.From(stream, Encoding.UTF8, canBeEmbedded: false);
        return CSharpSyntaxTree.ParseText(sourceText, options, path);
    }

    private static CSharpParseOptions BuildParseOptions(string? langVersionStr, List<string>? defines)
    {
        LanguageVersion langVersion = LanguageVersion.Latest;
        if (!string.IsNullOrWhiteSpace(langVersionStr)
            && LanguageVersionFacts.TryParse(langVersionStr.Trim(), out var parsed))
        {
            langVersion = parsed;
        }
        return new CSharpParseOptions(
            languageVersion: langVersion,
            documentationMode: DocumentationMode.Parse,
            preprocessorSymbols: defines ?? []);
    }

    private static NullableContextOptions ParseNullableOptions(string? value)
    {
        return value?.Trim().ToLowerInvariant() switch
        {
            "enable" => NullableContextOptions.Enable,
            "annotations" => NullableContextOptions.Annotations,
            "warnings" => NullableContextOptions.Warnings,
            _ => NullableContextOptions.Disable
        };
    }

    private static string GeneratorShortName(ISourceGenerator generator)
    {
        Type type = generator.GetGeneratorType();
        return string.IsNullOrEmpty(type.Name) ? "Generator" : type.Name;
    }

    private static string SanitizeHintName(string hintName)
    {
        string normalized = hintName.Replace('\\', '/');
        var segments = normalized
            .Split('/', StringSplitOptions.RemoveEmptyEntries)
            .Where(seg => seg != "." && seg != "..")
            .Select(SanitizeSegment)
            .ToList();

        string fileName = segments.Count == 0
            ? "Generated.g.cs"
            : string.Join("_", segments);

        if (!fileName.EndsWith(".cs", StringComparison.OrdinalIgnoreCase))
            fileName += ".g.cs";

        return fileName;
    }

    private static string SanitizeSegment(string segment)
    {
        char[] invalid = Path.GetInvalidFileNameChars();
        var sb = new StringBuilder(segment.Length);
        foreach (char ch in segment)
        {
            if (Array.IndexOf(invalid, ch) >= 0 || ch == ':' || ch == '/' || ch == '\\')
                sb.Append('_');
            else
                sb.Append(ch);
        }
        string clean = sb.ToString().Trim();
        return clean.Length == 0 ? "_" : clean;
    }

    private static ResponseMessage ErrorResponse(long id, string message, Stopwatch sw) =>
        new()
        {
            Id = id,
            Ok = false,
            Error = message,
            ElapsedMs = sw.ElapsedMilliseconds
        };
}
