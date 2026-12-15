; Unshipped analyzer release
; https://github.com/dotnet/roslyn-analyzers/blob/main/src/Microsoft.CodeAnalysis.Analyzers/ReleaseTrackingAnalyzers.Help.md

### New Rules

Rule ID | Category | Severity | Notes
--------|----------|----------|-------
CXRPC001 | Crossdock.Rpc | Error | ChattyCallAnalyzer, a contract method called inside a loop
CXRPC002 | Crossdock.Rpc | Error | ChattyCallAnalyzer, CXRPC001 suppressed without a reason
