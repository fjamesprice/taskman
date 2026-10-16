// Generates the Windows.UI.Xaml, WinUI 2 (Microsoft.UI.Xaml) and IDesktopWindowXamlSourceNative
// bindings that the `windows` 0.62 crate does not ship. Everything else is referenced from
// the `windows` crate so the types are interchangeable.
fn main() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
    let out = format!("{root}/src/bindings.rs");
    let winui = format!("{root}/winmd/Microsoft.UI.Xaml.winmd");

    let mut args: Vec<String> = vec!["--in".into(), "default".into(), winui, "--out".into(), out];

    // Types taken from the `windows` crate instead of being generated.
    let refs = [
        "Windows.Foundation",
        "Windows.UI.Color",
        "Windows.UI.Colors",
        "Windows.UI.WindowId",
        "Windows.UI.UIContext",
        "Windows.UI.Composition",
        "Windows.UI.Core",
        "Windows.UI.Text",
        "Windows.UI.Input",
        "Windows.UI.ViewManagement",
        "Windows.ApplicationModel",
        "Windows.System",
        "Windows.Graphics",
        "Windows.Storage",
        "Windows.Devices",
        "Windows.Globalization",
        "Windows.Media",
        "Windows.Web",
        "Windows.Security",
        "Windows.Data",
        "Windows.Win32.Foundation",
        "Windows.Win32.UI.WindowsAndMessaging",
    ];
    for r in refs {
        args.push("--reference".into());
        args.push(format!("windows,skip-root,{r}"));
    }

    args.push("--filter".into());
    for f in [
        "Windows.UI.Xaml.Application",
        "Windows.UI.Xaml.IApplicationFactory",
        "Windows.UI.Xaml.ResourceDictionary",
        "Windows.UI.Xaml.DependencyObject",
        "Windows.UI.Xaml.UIElement",
        "Windows.UI.Xaml.FrameworkElement",
        "Windows.UI.Xaml.XamlRoot",
        "Windows.UI.Xaml.RoutedEventHandler",
        "Windows.UI.Xaml.RoutedEventArgs",
        "Windows.UI.Xaml.SizeChangedEventHandler",
        "Windows.UI.Xaml.SizeChangedEventArgs",
        "Windows.UI.Xaml.Visibility",
        "Windows.UI.Xaml.ElementTheme",
        "Windows.UI.Xaml.Hosting.DesktopWindowXamlSource",
        "Windows.UI.Xaml.Hosting.WindowsXamlManager",
        "Windows.UI.Xaml.Hosting.ElementCompositionPreview",
        "Windows.UI.Xaml.Markup.XamlReader",
        "Windows.UI.Xaml.Markup.IXamlMetadataProvider",
        "Windows.UI.Xaml.Markup.IXamlType",
        "Windows.UI.Xaml.Markup.IXamlMember",
        "Windows.UI.Xaml.Markup.XmlnsDefinition",
        "Windows.UI.Xaml.Interop.TypeName",
        "Windows.UI.Xaml.Interop.TypeKind",
        "Windows.UI.Xaml.Controls.TextBlock",
        "Windows.UI.Xaml.Controls.Panel",
        "Windows.UI.Xaml.Controls.Grid",
        "Windows.UI.Xaml.Controls.UIElementCollection",
        "Windows.UI.Xaml.Controls.Control",
        "Windows.UI.Xaml.Controls.ContentControl",
        "Windows.UI.Xaml.Controls.ContentDialog",
        "Windows.UI.Xaml.Controls.ContentDialogResult",
        "Windows.UI.Xaml.Controls.Button",
        "Windows.UI.Xaml.Controls.Primitives.ButtonBase",
        "Windows.UI.Xaml.Controls.Primitives.FlyoutBase",
        "Windows.UI.Xaml.Media.CompositionTarget",
        "Windows.UI.Xaml.Media.RenderingEventArgs",
        "Microsoft.UI.Xaml.Controls.NavigationView",
        "Microsoft.UI.Xaml.Controls.NavigationViewItem",
        "Microsoft.UI.Xaml.Controls.NavigationViewItemBase",
        "Microsoft.UI.Xaml.Controls.NavigationViewSelectionChangedEventArgs",
        "Microsoft.UI.Xaml.Controls.XamlControlsResources",
        "Microsoft.UI.Xaml.XamlTypeInfo.XamlControlsXamlMetaDataProvider",
        "Windows.Win32.System.WinRT.Xaml.IDesktopWindowXamlSourceNative",
        "Windows.Win32.System.WinRT.Xaml.IDesktopWindowXamlSourceNative2",
    ] {
        args.push(f.into());
    }
    args.push("--implement".into());

    let warnings = windows_bindgen::bindgen(&args);
    println!("{warnings}");
}
