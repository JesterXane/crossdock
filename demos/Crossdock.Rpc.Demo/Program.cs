// The C# side of the ARCH 7 visual demo (JAM-674 decisions 16 and 56): PIM's ItemCatalog through the generated
// C# client and dispatch (Crossdock.Pim.Contracts.Wire). arch-rpc-demo's scene 6 runs it against the Rust demo.
//
//   dotnet run --project demos/Crossdock.Rpc.Demo -- serve [--port N]      # HTTP/2 on N, HTTP/1.1 on N+1 (default 8081)
//   dotnet run --project demos/Crossdock.Rpc.Demo -- call --addr http://127.0.0.1:8080
//
// ARCH 8's visual demo (JAM-675, decision 12), Location.cs:
//
//   dotnet run --project demos/Crossdock.Rpc.Demo -- location --scene <1-3|all>

using Crossdock.Pim.Contracts.Wire;
using Crossdock.Rpc;
using Crossdock.Rpc.Demo;

const string Usage = "usage: Crossdock.Rpc.Demo serve [--port N] | call --addr http://IP:PORT | location --scene <1-3|all>";

string? Option(string name) => args.SkipWhile(a => a != name).Skip(1).FirstOrDefault();

switch (args.FirstOrDefault())
{
    case "serve":
    {
        var port = int.TryParse(Option("--port"), out var p) ? p : 8081;
        await using var server = await DemoServer.StartAsync(port);
        Console.WriteLine($"C# demo serving pim.ItemCatalog; binary (HTTP/2): {server.Binary.ToString().TrimEnd('/')}");
        Console.WriteLine($"JSON (HTTP/1.1): {server.Json.ToString().TrimEnd('/')}");
        Console.Out.Flush();
        using var stop = new CancellationTokenSource();
        Console.CancelKeyPress += (_, e) =>
        {
            e.Cancel = true;
            stop.Cancel();
        };
        try
        {
            await Task.Delay(Timeout.Infinite, stop.Token);
        }
        catch (OperationCanceledException)
        {
        }

        return 0;
    }

    case "call":
    {
        if (Option("--addr") is not { } addr)
        {
            Console.Error.WriteLine(Usage);
            return 2;
        }

        using var channel = new RpcChannel(new Uri(addr));
        var ok = await Checks.RunAsync(new ItemCatalogClient(channel), Console.Out);
        Console.WriteLine(ok ? "every check passed" : "a check failed");
        return ok ? 0 : 1;
    }

    case "location":
    {
        var scene = Option("--scene");
        int[] scenes = scene == "all" ? [.. Enumerable.Range(1, Location.Scenes)]
            : int.TryParse(scene, out var n) && n is >= 1 and <= Location.Scenes ? [n]
            : [];
        if (scenes.Length == 0)
        {
            Console.Error.WriteLine(Usage);
            return 2;
        }

        var ok = true;
        foreach (var s in scenes)
        {
            ok &= await Location.RunAsync(s, Console.Out);
            Console.WriteLine();
        }

        Console.WriteLine(ok ? "every outcome was the expected one" : "an outcome was NOT the expected one");
        return ok ? 0 : 1;
    }

    default:
        Console.Error.WriteLine(Usage);
        return 2;
}
