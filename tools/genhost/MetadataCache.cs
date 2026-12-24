using System.Collections.Concurrent;
using Microsoft.CodeAnalysis;

namespace Rustlyn.GenHost;

/// <summary>
/// Shared metadata reference cache across assemblies, keyed by (normalized path, length, mtime).
/// Reads DLLs into memory so no reference file on disk is ever locked.
/// </summary>
internal sealed class MetadataCache
{
    private readonly record struct CacheEntry(long Length, long LastWriteTicks, MetadataReference Reference);

    private readonly ConcurrentDictionary<string, CacheEntry> _entries =
        new(OperatingSystem.IsWindows() ? StringComparer.OrdinalIgnoreCase : StringComparer.Ordinal);

    public MetadataReference? GetOrLoad(string rawPath, List<string> warnings)
    {
        if (string.IsNullOrWhiteSpace(rawPath))
            return null;

        string fullPath;
        try
        {
            fullPath = Path.GetFullPath(rawPath);
        }
        catch (Exception ex)
        {
            lock (warnings) warnings.Add($"invalid reference path '{rawPath}': {ex.Message}");
            return null;
        }

        FileInfo info;
        try
        {
            info = new FileInfo(fullPath);
            if (!info.Exists)
                return null;
        }
        catch
        {
            return null;
        }

        long len = info.Length;
        long ticks = info.LastWriteTimeUtc.Ticks;

        if (_entries.TryGetValue(fullPath, out var existing)
            && existing.Length == len
            && existing.LastWriteTicks == ticks)
        {
            return existing.Reference;
        }

        try
        {
            byte[] bytes = File.ReadAllBytes(fullPath);
            using var stream = new MemoryStream(bytes, writable: false);
            var reference = MetadataReference.CreateFromStream(stream, filePath: fullPath);
            _entries[fullPath] = new CacheEntry(len, ticks, reference);
            return reference;
        }
        catch (Exception ex)
        {
            lock (warnings) warnings.Add($"failed to read metadata reference '{fullPath}': {ex.Message}");
            return null;
        }
    }
}
