namespace Frame.AgentConnectors;

/// <summary>Trusted application settings for the Frame Server child process.</summary>
public sealed record AgentHostOptions
{
    /// <summary>Explicit binary path or command on PATH.</summary>
    public string Executable { get; init; } = "frame-agent-server";

    /// <summary>Host-owned JSON configuration path.</summary>
    public string? ConfigPath { get; init; }

    /// <summary>Separate diagnostic output. It can contain provider details.</summary>
    public Action<string>? OnStderr { get; init; }
}
