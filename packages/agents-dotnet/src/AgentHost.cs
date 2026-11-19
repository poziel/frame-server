using System.Diagnostics;
using System.Text;

namespace Frame.AgentConnectors;

/// <summary>An owned Frame Server process and a UTF-8 JSONL transport.</summary>
public sealed class AgentHost : IAsyncDisposable
{
    private static readonly TimeSpan ShutdownTimeout = TimeSpan.FromSeconds(20);
    private static readonly TimeSpan TerminationTimeout = TimeSpan.FromSeconds(5);
    private readonly Process _process;
    private readonly SemaphoreSlim _inputGate = new(1);
    private readonly object _gate = new();
    private readonly HashSet<Action<string>> _listeners = [];
    private bool _closed;
    private Task? _disposal;

    private AgentHost(Process process, Action<string>? onStderr)
    {
        _process = process;
        Completion = ObserveAsync(onStderr);
    }

    /// <summary>Completes with the process exit code after draining its output.</summary>
    public Task<int> Completion { get; }

    /// <summary>Starts the host process. Providers connect upon explicit protocol requests.</summary>
    public static AgentHost Start(AgentHostOptions? options = null)
    {
        options ??= new AgentHostOptions();
        var utf8 = new UTF8Encoding(encoderShouldEmitUTF8Identifier: false);
        var startInfo = new ProcessStartInfo(options.Executable)
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardInput = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            StandardInputEncoding = utf8,
            StandardOutputEncoding = utf8,
            StandardErrorEncoding = utf8,
        };
        if (options.ConfigPath is { } path)
        {
            startInfo.ArgumentList.Add("--config");
            startInfo.ArgumentList.Add(path);
        }

        var process = Process.Start(startInfo)
            ?? throw new InvalidOperationException("Agent host did not start");
        return new AgentHost(process, options.OnStderr);
    }

    /// <summary>Writes an existing JSONL chunk verbatim. Include the terminating newline.</summary>
    public async Task WriteAsync(string chunk)
    {
        await _inputGate.WaitAsync().ConfigureAwait(false);
        try
        {
            lock (_gate)
            {
                ThrowIfClosed();
            }
            await _process.StandardInput.WriteAsync(chunk).ConfigureAwait(false);
            await _process.StandardInput.FlushAsync().ConfigureAwait(false);
        }
        finally
        {
            _inputGate.Release();
        }
    }

    /// <summary>Observes UTF-8 chunks. The returned action unsubscribes that registration.</summary>
    public Action Subscribe(Action<string> listener)
    {
        ArgumentNullException.ThrowIfNull(listener);
        Action<string> subscription = chunk => listener(chunk);
        lock (_gate)
        {
            ThrowIfClosed();
            _listeners.Add(subscription);
        }
        return () =>
        {
            lock (_gate)
            {
                _listeners.Remove(subscription);
            }
        };
    }

    /// <summary>Closes stdin, drains output, and waits for the process to exit.</summary>
    public ValueTask DisposeAsync()
    {
        lock (_gate)
        {
            _closed = true;
            return new ValueTask(_disposal ??= StopAsync());
        }
    }

    private async Task ObserveOutputAsync(StreamReader reader, Action<string>? receive)
    {
        var buffer = new char[8192];
        var carry = 0;
        int read;
        while ((read = await reader.ReadAsync(buffer.AsMemory(carry)).ConfigureAwait(false)) > 0)
        {
            var count = read + carry;
            // A read can end between the UTF-16 units of a non-BMP character.
            carry = char.IsHighSurrogate(buffer[count - 1]) ? 1 : 0;
            if (receive is not null && count > carry)
            {
                Notify(receive, new string(buffer, 0, count - carry));
            }
            if (carry != 0) buffer[0] = buffer[count - 1];
        }
    }

    private async Task<int> ObserveAsync(Action<string>? onStderr)
    {
        try
        {
            await Task.WhenAll(
                ObserveOutputAsync(_process.StandardOutput, NotifySubscribers),
                ObserveOutputAsync(_process.StandardError, onStderr),
                _process.WaitForExitAsync()).ConfigureAwait(false);
            return _process.ExitCode;
        }
        finally
        {
            lock (_gate)
            {
                _closed = true;
                _listeners.Clear();
            }
        }
    }

    private async Task StopAsync()
    {
        var shutdown = Task.WhenAll(CloseInputAsync(), Completion);
        try
        {
            await shutdown.WaitAsync(ShutdownTimeout).ConfigureAwait(false);
        }
        catch (TimeoutException)
        {
            try
            {
                _process.Kill(entireProcessTree: true);
            }
            catch (InvalidOperationException) when (_process.HasExited)
            {
                // The process exited between the deadline and termination.
            }
            await shutdown.WaitAsync(TerminationTimeout).ConfigureAwait(false);
        }
        finally
        {
            _process.Dispose();
        }
    }

    private async Task CloseInputAsync()
    {
        await _inputGate.WaitAsync().ConfigureAwait(false);
        try
        {
            await _process.StandardInput.DisposeAsync().ConfigureAwait(false);
        }
        catch (IOException)
        {
            // The peer already closed stdin.
        }
        finally
        {
            _inputGate.Release();
        }
    }

    private void ThrowIfClosed()
    {
        if (_closed) throw new ObjectDisposedException(nameof(AgentHost));
    }

    private void NotifySubscribers(string chunk)
    {
        Action<string>[] listeners;
        lock (_gate)
        {
            listeners = [.. _listeners];
        }
        foreach (var listener in listeners)
        {
            Notify(listener, chunk);
        }
    }

    private static void Notify(Action<string> listener, string chunk)
    {
        try
        {
            listener(chunk);
        }
        catch
        {
            // Subscriber failures do not interrupt other subscribers or the transport.
        }
    }
}
