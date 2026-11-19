using System.Text;
using Frame.AgentConnectors;

if (args.Length != 2)
{
    Console.Error.WriteLine("Usage: Relay <frame-agent-server> <config.json>");
    return 2;
}

var utf8 = new UTF8Encoding(encoderShouldEmitUTF8Identifier: false);
using var input = new StreamReader(Console.OpenStandardInput(), utf8);
using var output = new StreamWriter(Console.OpenStandardOutput(), utf8) { AutoFlush = true };
await using var host = AgentHost.Start(new AgentHostOptions
{
    Executable = args[0],
    ConfigPath = args[1],
    OnStderr = Console.Error.Write,
});
using var stopping = new CancellationTokenSource();
var outputFailure = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
host.Subscribe(chunk =>
{
    try
    {
        output.Write(chunk);
    }
    catch (IOException error)
    {
        outputFailure.TrySetException(error);
    }
});

var forward = ForwardAsync();
try
{
    await await Task.WhenAny(forward, host.Completion, outputFailure.Task);
}
finally
{
    stopping.Cancel();
    await host.DisposeAsync();
}
return await host.Completion;

async Task ForwardAsync()
{
    // Read complete lines so a UTF-8 scalar cannot be split across writes.
    while (await input.ReadLineAsync(stopping.Token) is { } line)
    {
        await host.WriteAsync(line + "\n");
    }
}
