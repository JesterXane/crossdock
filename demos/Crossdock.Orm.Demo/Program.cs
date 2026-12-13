using System.Globalization;
using Crossdock.Orm.Demo;

// ORM 6's demo (JAM-963 decision 19), narrated step by step:
//   build  dotnet build on a project with a copy of the Pim module's schema file generates, compiles and stamps its C#;
//   skip   building again with nothing changed, or only touched, skips the compiler; a real change regenerates;
//   error  a declared query with a misspelled column fails the build with one error located in the schema file;
//   run    the C# this demo's own build generated runs on the in-memory executor: dirty bits, views, typed calls.
//   dotnet run --project demos/Crossdock.Orm.Demo -- [build | skip | error | run | all] [--pace <factor>] [--no-color]
// The build scenes need Rust (the toolchain pinned in orm/rust-toolchain.toml), like any build of a project with
// OrmSchema items. The throwaway project is written under this demo's obj/ folder and deleted afterwards.
// Exits 0 only if every scene behaved.
var scene = "all";
var pace = 1.0;
var color = Environment.GetEnvironmentVariable("NO_COLOR") is null or "";
for (var i = 0; i < args.Length; i++)
{
    switch (args[i])
    {
        case "build" or "skip" or "error" or "run" or "all":
            scene = args[i];
            break;
        case "--pace" when i + 1 < args.Length
            && double.TryParse(args[i + 1], NumberStyles.Float, CultureInfo.InvariantCulture, out var p) && p >= 0:
            pace = p;
            i++;
            break;
        case "--no-color":
            color = false;
            break;
        default:
            Console.Error.WriteLine("usage: [build | skip | error | run | all] [--pace <factor>] [--no-color]");
            return 2;
    }
}

return DemoRunner.Run(scene, new Narrator(Console.Out, color, pace)) ? 0 : 1;
