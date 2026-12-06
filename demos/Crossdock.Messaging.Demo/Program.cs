using System.Globalization;
using Crossdock.Messaging.Demo;
using Crossdock.Messaging.Demo.Scenarios;

// The Messaging storage engine demo (MSG 1), narrated step by step:
//   dotnet run --project demos/Crossdock.Messaging.Demo -- [crash-recovery | compaction | all] [--pace <factor>] [--no-color]
// --pace scales the pauses between steps (1 by default, 0 for none). Logs are written to a temporary directory and deleted
// afterwards. "child-writer" is the writer process the crash-recovery scenario starts; it is not meant to be run by hand.
if (args is [ChildWriter.Command, ..])
    return ChildWriter.Run(args);

var scenario = "all";
var pace = 1.0;
var color = Environment.GetEnvironmentVariable("NO_COLOR") is null or "";
for (var i = 0; i < args.Length; i++)
{
    switch (args[i])
    {
        case "crash-recovery" or "compaction" or "all":
            scenario = args[i];
            break;
        case "--pace" when i + 1 < args.Length && double.TryParse(args[i + 1], NumberStyles.Float, CultureInfo.InvariantCulture, out var p) && p >= 0:
            pace = p;
            i++;
            break;
        case "--no-color":
            color = false;
            break;
        default:
            Console.Error.WriteLine("usage: [crash-recovery | compaction | all] [--pace <factor>] [--no-color]");
            return 2;
    }
}

return DemoRunner.Run(scenario, new Narrator(Console.Out, color, pace)) ? 0 : 1;
