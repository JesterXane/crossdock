using System.CodeDom.Compiler;
using System.Reflection;
using System.Text;

namespace Crossdock.ContractIdl.Tests;

/// <summary>
/// The public C# surface of an assembly's hand-written types, one line per type and per public member, sorted by ordinal
/// comparison (wiki ARCH-Contract-IDL-Format, "Snapshots and version bumps"; ARCH 2). A type marked
/// <c>[GeneratedCode("arch-idlgen", ...)]</c> is the IDL's and is covered by the IDL snapshot instead.
/// </summary>
public static class PublicSurface
{
    private const BindingFlags Declared =
        BindingFlags.Public | BindingFlags.Instance | BindingFlags.Static | BindingFlags.DeclaredOnly;

    /// <summary>The surface lines of <paramref name="assembly"/>'s hand-written public types.</summary>
    public static IReadOnlyList<string> Of(Assembly assembly)
    {
        var lines = new List<string>();
        foreach (var type in assembly.GetExportedTypes().Where(t => !IsGenerated(t)))
        {
            var name = Name(type);
            lines.Add($"type {name} : {Kind(type)}{Bases(type)}");
            foreach (var c in type.GetConstructors(Declared))
                lines.Add($"ctor {name}({Parameters(c)})");
            foreach (var m in type.GetMethods(Declared).Where(m => !m.IsSpecialName && !m.Name.StartsWith('<')))
                lines.Add($"method {name}.{m.Name}{GenericArity(m)}({Parameters(m)}) -> {Name(m.ReturnType)}{(m.IsStatic ? " static" : "")}");
            foreach (var p in type.GetProperties(Declared))
            {
                var access = (p.GetMethod?.IsPublic == true ? " get" : "") + (p.SetMethod?.IsPublic == true ? (IsInit(p.SetMethod) ? " init" : " set") : "");
                var isStatic = (p.GetMethod ?? p.SetMethod)!.IsStatic ? " static" : "";
                lines.Add($"property {name}.{p.Name} : {Name(p.PropertyType)}{access}{isStatic}");
            }

            foreach (var f in type.GetFields(Declared).Where(f => !f.IsSpecialName))
                lines.Add($"field {name}.{f.Name} : {Name(f.FieldType)}{(f.IsLiteral ? " = " + Literal(f.GetRawConstantValue()) : f.IsStatic ? " static" : "")}");
            foreach (var e in type.GetEvents(Declared))
                lines.Add($"event {name}.{e.Name} : {Name(e.EventHandlerType!)}");
        }

        lines.Sort(StringComparer.Ordinal);
        return lines;
    }

    private static bool IsGenerated(Type type) =>
        type.GetCustomAttribute<GeneratedCodeAttribute>()?.Tool == "arch-idlgen";

    private static bool IsInit(MethodInfo setter) =>
        setter.ReturnParameter.GetRequiredCustomModifiers().Any(m => m.FullName == "System.Runtime.CompilerServices.IsExternalInit");

    private static string Kind(Type type) =>
        type.IsInterface ? "interface"
        : type.IsEnum ? "enum"
        : typeof(Delegate).IsAssignableFrom(type) ? "delegate"
        : type.IsValueType ? "struct"
        : type.IsAbstract && type.IsSealed ? "static class"
        : type.IsAbstract ? "abstract class"
        : type.IsSealed ? "sealed class"
        : "class";

    private static string Bases(Type type)
    {
        var bases = new List<string>();
        if (type.BaseType is { } b && b != typeof(object) && b != typeof(ValueType) && b != typeof(Enum))
            bases.Add(Name(b));
        bases.AddRange(type.GetInterfaces().Select(Name).Order(StringComparer.Ordinal));
        if (type.IsEnum)
            bases.Add(Name(Enum.GetUnderlyingType(type)));
        return bases.Count == 0 ? "" : " : " + string.Join(", ", bases);
    }

    private static string GenericArity(MethodInfo m) =>
        m.IsGenericMethodDefinition ? "<" + string.Join(", ", m.GetGenericArguments().Select(a => a.Name)) + ">" : "";

    private static string Parameters(MethodBase m) =>
        string.Join(", ", m.GetParameters().Select(p =>
            (p.IsOut ? "out " : p.ParameterType.IsByRef ? "ref " : "") + Name(p.ParameterType) + " " + p.Name +
            (p.HasDefaultValue ? " = " + Literal(p.DefaultValue) : "")));

    private static string Literal(object? value) => value switch
    {
        null => "null",
        string s => "\"" + s + "\"",
        bool b => b ? "true" : "false",
        IFormattable f => f.ToString(null, System.Globalization.CultureInfo.InvariantCulture),
        _ => value.ToString() ?? "",
    };

    /// <summary>A type's name with its namespace and generic arguments, the same on every runtime and platform.</summary>
    public static string Name(Type type)
    {
        if (type.IsByRef)
            return Name(type.GetElementType()!);
        if (type.IsArray)
            return Name(type.GetElementType()!) + "[" + new string(',', type.GetArrayRank() - 1) + "]";
        if (type.IsGenericParameter)
            return type.Name;
        if (Nullable.GetUnderlyingType(type) is { } inner)
            return Name(inner) + "?";
        var name = new StringBuilder();
        if (type.IsNested)
            name.Append(Name(type.DeclaringType!)).Append('+');
        else if (!string.IsNullOrEmpty(type.Namespace))
            name.Append(type.Namespace).Append('.');
        var tick = type.Name.IndexOf('`');
        name.Append(tick < 0 ? type.Name : type.Name[..tick]);
        if (type.IsGenericType)
        {
            var args = type.GetGenericArguments();
            var own = type.IsNested ? args.Skip(type.DeclaringType!.GetGenericArguments().Length) : args;
            var list = own.Select(Name).ToList();
            if (list.Count > 0)
                name.Append('<').Append(string.Join(", ", list)).Append('>');
        }

        return name.ToString();
    }
}
