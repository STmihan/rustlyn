using System.Text.Json.Serialization;

namespace Rustlyn.GenHost;

internal sealed class RequestMessage
{
    [JsonPropertyName("id")]
    public long Id { get; set; }

    [JsonPropertyName("cmd")]
    public string Cmd { get; set; } = string.Empty;

    [JsonPropertyName("assembly")]
    public string? Assembly { get; set; }

    [JsonPropertyName("langVersion")]
    public string? LangVersion { get; set; }

    [JsonPropertyName("nullable")]
    public string? Nullable { get; set; }

    [JsonPropertyName("defines")]
    public List<string>? Defines { get; set; }

    [JsonPropertyName("sources")]
    public List<string>? Sources { get; set; }

    [JsonPropertyName("references")]
    public List<string>? References { get; set; }

    [JsonPropertyName("analyzers")]
    public List<string>? Analyzers { get; set; }

    [JsonPropertyName("additionalFiles")]
    public List<string>? AdditionalFiles { get; set; }

    [JsonPropertyName("analyzerConfigFiles")]
    public List<string>? AnalyzerConfigFiles { get; set; }

    [JsonPropertyName("outputDir")]
    public string? OutputDir { get; set; }

    [JsonPropertyName("changed")]
    public List<ChangedFile>? Changed { get; set; }

    [JsonPropertyName("removed")]
    public List<string>? Removed { get; set; }
}

internal sealed class ChangedFile
{
    [JsonPropertyName("path")]
    public string Path { get; set; } = string.Empty;

    [JsonPropertyName("text")]
    public string? Text { get; set; }
}

internal sealed class ResponseMessage
{
    [JsonPropertyName("id")]
    public long Id { get; set; }

    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("error")]
    [JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingNull)]
    public string? Error { get; set; }

    [JsonPropertyName("generatedCount")]
    public int GeneratedCount { get; set; }

    [JsonPropertyName("changed")]
    public bool Changed { get; set; }

    [JsonPropertyName("changedFiles")]
    public List<string> ChangedFiles { get; set; } = [];

    [JsonPropertyName("removedFiles")]
    public List<string> RemovedFiles { get; set; } = [];

    [JsonPropertyName("elapsedMs")]
    public long ElapsedMs { get; set; }

    [JsonPropertyName("warnings")]
    public List<string> Warnings { get; set; } = [];
}
