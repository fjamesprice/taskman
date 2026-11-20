//! Generates the XAML bindings into OUT_DIR/bindings.rs with windows-bindgen 0.66.0, the way
//! the phase 0 spike's generator did (spikes\xaml-island\gen), with a wider type filter.
//! Methods whose parameter types fall outside the filter are skipped by the generator, so a
//! missing method usually means a type is missing from FILTER.

const REFERENCES: &[&str] = &[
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

const FILTER: &[&str] = &[
    // Application and resources
    "Windows.UI.Xaml.Application",
    "Windows.UI.Xaml.ApplicationHighContrastAdjustment",
    "Windows.UI.Xaml.IApplicationFactory",
    "Windows.UI.Xaml.ApplicationTheme",
    "Windows.UI.Xaml.ResourceDictionary",
    "Windows.UI.Xaml.DependencyObject",
    "Windows.UI.Xaml.DependencyProperty",
    "Windows.UI.Xaml.UIElement",
    "Windows.UI.Xaml.RoutedEvent",
    "Windows.UI.Xaml.FrameworkElement",
    "Windows.UI.Xaml.XamlRoot",
    "Windows.UI.Xaml.XamlRootChangedEventArgs",
    "Windows.UI.Xaml.RoutedEventHandler",
    "Windows.UI.Xaml.RoutedEventArgs",
    "Windows.UI.Xaml.SizeChangedEventHandler",
    "Windows.UI.Xaml.SizeChangedEventArgs",
    "Windows.UI.Xaml.Visibility",
    "Windows.UI.Xaml.ElementTheme",
    "Windows.UI.Xaml.Thickness",
    "Windows.UI.Xaml.CornerRadius",
    "Windows.UI.Xaml.FocusState",
    "Windows.UI.Xaml.GridLength",
    "Windows.UI.Xaml.GridUnitType",
    "Windows.UI.Xaml.Controls.ColumnDefinition",
    "Windows.UI.Xaml.Controls.RowDefinition",
    "Windows.UI.Xaml.Controls.ColumnDefinitionCollection",
    "Windows.UI.Xaml.Controls.RowDefinitionCollection",
    "Windows.UI.Xaml.Controls.TextChangedEventHandler",
    "Windows.UI.Xaml.Controls.TextChangedEventArgs",
    "Windows.UI.Xaml.Controls.AppBarSeparator",
    "Windows.UI.Xaml.Controls.ICommandBarElement",
    "Windows.UI.Xaml.Controls.ComboBoxItem",
    "Windows.UI.Xaml.Controls.ToolTipService",
    "Windows.UI.Xaml.Controls.ToolTip",
    "Windows.UI.Xaml.VisualStateManager",
    "Windows.UI.Xaml.Input.FocusManager",
    "Windows.UI.Xaml.Input.GettingFocusEventArgs",
    "Windows.UI.Xaml.Input.FocusNavigationDirection",
    "Windows.UI.Xaml.Input.FocusInputDeviceKind",
    "Windows.UI.Xaml.Input.KeyboardNavigationMode",
    "Windows.UI.Xaml.Media.GeneralTransform",
    "Windows.UI.Xaml.Media.VisualTreeHelper",
    "Windows.UI.Xaml.Automation.AutomationProperties",
    // Hosting
    "Windows.UI.Xaml.Hosting.DesktopWindowXamlSource",
    "Windows.UI.Xaml.Hosting.DesktopWindowXamlSourceTakeFocusRequestedEventArgs",
    "Windows.UI.Xaml.Hosting.WindowsXamlManager",
    "Windows.UI.Xaml.Hosting.ElementCompositionPreview",
    "Windows.UI.Xaml.Hosting.XamlSourceFocusNavigationRequest",
    "Windows.UI.Xaml.Hosting.XamlSourceFocusNavigationResult",
    "Windows.UI.Xaml.Hosting.XamlSourceFocusNavigationReason",
    // Markup and binding
    "Windows.UI.Xaml.Markup.XamlReader",
    "Windows.UI.Xaml.Markup.IXamlMetadataProvider",
    "Windows.UI.Xaml.Markup.IXamlType",
    "Windows.UI.Xaml.Markup.IXamlMember",
    "Windows.UI.Xaml.Markup.XmlnsDefinition",
    "Windows.UI.Xaml.Interop.TypeName",
    "Windows.UI.Xaml.Interop.TypeKind",
    "Windows.UI.Xaml.Data.INotifyPropertyChanged",
    "Windows.UI.Xaml.Data.PropertyChangedEventHandler",
    "Windows.UI.Xaml.Data.PropertyChangedEventArgs",
    "Windows.UI.Xaml.Data.ICustomPropertyProvider",
    "Windows.UI.Xaml.Data.ICustomProperty",
    // Controls
    "Windows.UI.Xaml.Controls.TextBlock",
    "Windows.UI.Xaml.Shapes.Shape",
    "Windows.UI.Xaml.TextTrimming",
    "Windows.UI.Xaml.Controls.TextBox",
    "Windows.UI.Xaml.Controls.AutoSuggestBox",
    "Windows.UI.Xaml.Controls.AutoSuggestBoxTextChangedEventArgs",
    "Windows.UI.Xaml.Controls.AutoSuggestBoxQuerySubmittedEventArgs",
    "Windows.UI.Xaml.Controls.Panel",
    "Windows.UI.Xaml.Controls.Grid",
    "Windows.UI.Xaml.Controls.StackPanel",
    "Windows.UI.Xaml.Controls.Border",
    "Windows.UI.Xaml.Controls.UIElementCollection",
    "Windows.UI.Xaml.Controls.Control",
    "Windows.UI.Xaml.Controls.ContentControl",
    "Windows.UI.Xaml.Controls.ContentDialog",
    "Windows.UI.Xaml.Controls.ContentDialogResult",
    "Windows.UI.Xaml.Controls.ContentDialogOpenedEventArgs",
    "Windows.UI.Xaml.Controls.Button",
    "Windows.UI.Xaml.Controls.HyperlinkButton",
    "Windows.UI.Xaml.Controls.AppBar",
    "Windows.UI.Xaml.Controls.AppBarButton",
    "Windows.UI.Xaml.Controls.AppBarToggleButton",
    "Windows.UI.Xaml.Controls.CommandBar",
    "Windows.UI.Xaml.Controls.MenuFlyout",
    "Windows.UI.Xaml.Controls.MenuFlyoutItem",
    "Windows.UI.Xaml.Controls.MenuFlyoutItemBase",
    "Windows.UI.Xaml.Controls.ToggleMenuFlyoutItem",
    "Windows.UI.Xaml.Controls.ComboBox",
    "Windows.UI.Xaml.Controls.ItemsControl",
    "Windows.UI.Xaml.Controls.ItemCollection",
    "Windows.UI.Xaml.Controls.SelectionChangedEventHandler",
    "Windows.UI.Xaml.Controls.SelectionChangedEventArgs",
    "Windows.UI.Xaml.Controls.ScrollViewer",
    "Windows.UI.Xaml.Controls.ScrollViewerViewChangedEventArgs",
    "Windows.UI.Xaml.Controls.CheckBox",
    "Windows.UI.Xaml.Controls.RadioButton",
    "Windows.UI.Xaml.Controls.ToggleSwitch",
    "Windows.UI.Xaml.Controls.Canvas",
    "Windows.UI.Xaml.Controls.FontIcon",
    "Windows.UI.Xaml.Controls.IconElement",
    "Windows.UI.Xaml.Controls.Primitives.ButtonBase",
    "Windows.UI.Xaml.Controls.Primitives.ToggleButton",
    "Windows.UI.Xaml.Controls.Primitives.FlyoutBase",
    "Windows.UI.Xaml.Controls.Primitives.Selector",
    "Windows.UI.Xaml.Controls.Primitives.SelectorItem",
    // Input
    "Windows.UI.Xaml.Input.PointerRoutedEventArgs",
    "Windows.UI.Xaml.Input.Pointer",
    "Windows.UI.Xaml.Input.PointerEventHandler",
    "Windows.UI.Xaml.Input.TappedRoutedEventArgs",
    "Windows.UI.Xaml.Input.TappedEventHandler",
    "Windows.UI.Xaml.Input.DoubleTappedRoutedEventArgs",
    "Windows.UI.Xaml.Input.DoubleTappedEventHandler",
    "Windows.UI.Xaml.Input.RightTappedRoutedEventArgs",
    "Windows.UI.Xaml.Input.RightTappedEventHandler",
    "Windows.UI.Xaml.Input.KeyRoutedEventArgs",
    "Windows.UI.Xaml.Input.KeyEventHandler",
    "Windows.UI.Xaml.Input.KeyboardAccelerator",
    "Windows.UI.Xaml.Input.KeyboardAcceleratorInvokedEventArgs",
    // Media
    "Windows.UI.Xaml.Media.CompositionTarget",
    "Windows.UI.Xaml.Media.RenderingEventArgs",
    "Windows.UI.Xaml.Media.Brush",
    "Windows.UI.Xaml.Media.ImageSource",
    "Windows.UI.Xaml.Media.Imaging.SoftwareBitmapSource",
    "Windows.UI.Xaml.Controls.Image",
    "Windows.UI.Xaml.Media.SolidColorBrush",
    // WinUI 2
    "Microsoft.UI.Xaml.Controls.NavigationView",
    "Microsoft.UI.Xaml.Controls.NavigationViewItem",
    "Microsoft.UI.Xaml.Controls.NavigationViewItemBase",
    "Microsoft.UI.Xaml.Controls.NavigationViewSelectionChangedEventArgs",
    "Microsoft.UI.Xaml.Controls.NavigationViewItemInvokedEventArgs",
    "Microsoft.UI.Xaml.Controls.NavigationViewDisplayMode",
    "Microsoft.UI.Xaml.Controls.NavigationViewPaneDisplayMode",
    "Microsoft.UI.Xaml.Controls.XamlControlsResources",
    "Microsoft.UI.Xaml.XamlTypeInfo.XamlControlsXamlMetaDataProvider",
    // XAML Islands interop
    "Windows.Win32.System.WinRT.Xaml.IDesktopWindowXamlSourceNative",
    "Windows.Win32.System.WinRT.Xaml.IDesktopWindowXamlSourceNative2",
];

fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let winui = format!("{dir}/winmd/Microsoft.UI.Xaml.winmd");
    println!("cargo:rerun-if-changed={winui}");
    println!("cargo:rerun-if-changed=build.rs");
    let out_dir = std::env::var("OUT_DIR").unwrap();
    let out = format!("{out_dir}/bindings.rs");

    let mut args: Vec<String> = vec!["--in".into(), "default".into(), winui, "--out".into(), out.clone()];
    for r in REFERENCES {
        args.push("--reference".into());
        args.push(format!("windows,skip-root,{r}"));
    }
    args.push("--filter".into());
    args.extend(FILTER.iter().map(|s| s.to_string()));
    args.push("--implement".into());
    // The generator lists every method it skips; they go to OUT_DIR/skipped.txt rather than
    // into cargo warnings.
    let warnings = windows_bindgen::bindgen(&args).to_string();
    std::fs::write(format!("{out_dir}/skipped.txt"), warnings).unwrap();

    // `include!` rejects the generated file's inner `#![allow(...)]`; lib.rs carries it.
    let mut text = std::fs::read_to_string(&out).unwrap();
    if let Some(start) = text.find("#![") {
        let end = start + text[start..].find(")]").unwrap() + 2;
        text.replace_range(start..end, "");
    }
    // windows-collections 0.3.2 has no observable collections; `windows` 0.62.2 keeps them.
    let text = text
        .replace("windows_collections::IObservableVector", "windows::Foundation::Collections::IObservableVector")
        .replace("windows_collections::VectorChangedEventHandler", "windows::Foundation::Collections::VectorChangedEventHandler");
    std::fs::write(&out, text).unwrap();
}
