use super::*;

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU: &str = "com.canonical.dbusmenu";
const MENU_PATH: &str = "/Menu";
const ITEM_XML: &str = r#"<node><interface name="org.kde.StatusNotifierItem">
<property name="Category" type="s" access="read"/><property name="Id" type="s" access="read"/><property name="Title" type="s" access="read"/><property name="Status" type="s" access="read"/><property name="IconName" type="s" access="read"/><property name="Menu" type="o" access="read"/><property name="ItemIsMenu" type="b" access="read"/>
<method name="Activate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method><method name="SecondaryActivate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method></interface></node>"#;
const MENU_XML: &str = r#"<node><interface name="com.canonical.dbusmenu">
<property name="Version" type="u" access="read"/><property name="TextDirection" type="s" access="read"/><property name="Status" type="s" access="read"/>
<method name="GetLayout"><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="as" direction="in"/><arg type="u" direction="out"/><arg type="(ia{sv}av)" direction="out"/></method>
<method name="AboutToShow"><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
<method name="GetGroupProperties"><arg type="ai" direction="in"/><arg type="as" direction="in"/><arg type="a(ia{sv})" direction="out"/></method>
<method name="GetProperty"><arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/></method>
<method name="Event"><arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="in"/><arg type="u" direction="in"/></method>
</interface></node>"#;

type Method = unsafe extern "C" fn(Ptr, Str, Str, Str, Str, Ptr, Ptr, Ptr);
type GetProperty = unsafe extern "C" fn(Ptr, Str, Str, Str, Str, *mut Ptr, Ptr) -> Ptr;
#[repr(C)]
pub(super) struct VTable {
    method: Method,
    get: GetProperty,
    set: Option<unsafe extern "C" fn()>,
    padding: [usize; 8],
}
static TABLE: VTable = VTable {
    method,
    get: property,
    set: None,
    padding: [0; 8],
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Offline wire check requires the optional GIO desktop library; never connects to a bus."]
    fn desktop_wire_types_and_introspection() {
        let gio = Gio::load().unwrap();
        for (interface, xml) in [(ITEM, ITEM_XML), (MENU, MENU_XML)] {
            let node =
                unsafe { (gio.g_dbus_node_info_new_for_xml)(c(xml).unwrap().as_ptr(), null_mut()) };
            assert!(!node.is_null());
            assert!(
                !unsafe {
                    (gio.g_dbus_node_info_lookup_interface)(node, c(interface).unwrap().as_ptr())
                }
                .is_null()
            );
            unsafe { (gio.g_dbus_node_info_unref)(node) };
        }
        let body=Variant::wrap(&gio,parse(&gio,"(uint32 0, {'shortcuts': <[('record', {'trigger_description': <'Ctrl+Space'>})]>})")).unwrap();
        assert_eq!(body.kind(), "(ua{sv})");
        assert_eq!(
            body.child(1)
                .unwrap()
                .field(c"shortcuts")
                .unwrap()
                .rows()
                .unwrap(),
            [("record".into(), "Ctrl+Space".into())]
        );
        assert!(body.child(0).unwrap().field(c"shortcuts").is_err());
        for (s, expected) in [
            (
                "(objectpath '/session/a',[('record', {'preferred_trigger': <'CTRL+space'>})],'',{'handle_token': <'bind'>})",
                "(oa(sa{sv})sa{sv})",
            ),
            (
                "(objectpath '/session/a','record',uint64 42,@a{sv} {})",
                "(osta{sv})",
            ),
            (
                "(uint32 1,(0,{'children-display': <'submenu'>},[<(1,{'label': <'Restore Utterlane'>},@av [])>]))",
                "(u(ia{sv}av))",
            ),
        ] {
            assert_eq!(
                Variant::wrap(&gio, parse(&gio, s)).unwrap().kind(),
                expected
            );
        }
    }
}
struct Item<'a> {
    g: &'a Gio,
    sink: &'a EventSink,
    ready: std::cell::Cell<bool>,
}
fn parse(g: &Gio, value: &str) -> Ptr {
    c(value).map_or(null_mut(), |s| unsafe {
        let parsed = (g.g_variant_parse)(null_mut(), s.as_ptr(), null(), null_mut(), null_mut());
        if parsed.is_null() {
            parsed
        } else {
            (g.g_variant_take_ref)(parsed)
        }
    })
}
unsafe extern "C" fn property(
    _: Ptr,
    _: Str,
    _: Str,
    iface: Str,
    key: Str,
    _: *mut Ptr,
    user: Ptr,
) -> Ptr {
    let item = unsafe { &*user.cast::<Item<'_>>() };
    let value = match unsafe { (text(iface), text(key)) } {
        (Ok(ITEM), Ok("Category")) => "'ApplicationStatus'",
        (Ok(ITEM), Ok("Id")) => "'utterlane'",
        (Ok(ITEM), Ok("Title")) => "'Utterlane'",
        (Ok(ITEM), Ok("Status")) => "'Active'",
        (Ok(ITEM), Ok("IconName")) => "'audio-input-microphone'",
        (Ok(ITEM), Ok("Menu")) => "objectpath '/Menu'",
        (Ok(ITEM), Ok("ItemIsMenu")) => "false",
        (Ok(MENU), Ok("Version")) => "uint32 3",
        (Ok(MENU), Ok("TextDirection")) => "'ltr'",
        (Ok(MENU), Ok("Status")) => "'normal'",
        _ => return null_mut(),
    };
    parse(item.g, value)
}

unsafe extern "C" fn method(
    _: Ptr,
    _: Str,
    _: Str,
    iface: Str,
    name: Str,
    args: Ptr,
    invocation: Ptr,
    user: Ptr,
) {
    let item = unsafe { &*user.cast::<Item<'_>>() };
    let args = Variant(item.g, unsafe { (item.g.g_variant_ref)(args) });
    let result = (|| -> io::Result<String> {
        match unsafe { (text(iface), text(name)) } {
            (Ok(ITEM), Ok("Activate" | "SecondaryActivate")) => {
                if item.ready.get() {
                    item.sink.send(PlatformEvent::Action(
                        if unsafe { text(name) }? == "Activate" {
                            Intent::Restore
                        } else {
                            Intent::ShowHud
                        },
                    ));
                }
                Ok("()".into())
            }
            (Ok(MENU), Ok("AboutToShow")) => Ok("(false,)".into()),
            (Ok(MENU), Ok("GetProperty")) => {
                let id = unsafe { (item.g.g_variant_get_int32)(args.child(0)?.1) };
                let key = args.child(1)?;
                let value = match (id, key.string()?) {
                    (0, "children-display") => "'submenu'",
                    (1, "label") => "'Restore Utterlane'",
                    (2, "label") => "'Show HUD'",
                    (3, "label") => "'Quit Utterlane'",
                    (0..=3, "visible" | "enabled") => "true",
                    _ => return Err(bad()),
                };
                Ok(format!("(<{value}>,)"))
            }
            (Ok(MENU), Ok("GetGroupProperties")) => {
                let ids = args.child(0)?;
                if ids.len() > 128 {
                    return Err(bad());
                }
                let which: Vec<i32> = (0..ids.len())
                    .map(|i| Ok(unsafe { (item.g.g_variant_get_int32)(ids.child(i)?.1) }))
                    .collect::<io::Result<_>>()?;
                let entries = [
                    "(0, {'children-display': <'submenu'>})",
                    "(1, {'label': <'Restore Utterlane'>})",
                    "(2, {'label': <'Show HUD'>})",
                    "(3, {'label': <'Quit Utterlane'>})",
                ];
                let rows: Vec<_> = entries
                    .into_iter()
                    .enumerate()
                    .filter(|(id, _)| which.is_empty() || which.contains(&(*id as i32)))
                    .map(|(_, row)| row)
                    .collect();
                Ok(format!("(@a(ia{{sv}}) [{}],)", rows.join(",")))
            }
            (Ok(MENU), Ok("GetLayout")) => {
                let id = unsafe { (item.g.g_variant_get_int32)(args.child(0)?.1) };
                let depth = unsafe { (item.g.g_variant_get_int32)(args.child(1)?.1) };
                let restore = "(1, {'label': <'Restore Utterlane'>}, @av [])";
                let hud = "(2, {'label': <'Show HUD'>}, @av [])";
                let quit = "(3, {'label': <'Quit Utterlane'>}, @av [])";
                let row = match id {
                    0 if depth != 0 => {
                        format!("(0, {{'children-display': <'submenu'>}}, [<{restore}>,<{hud}>,<{quit}>])")
                    }
                    0 => "(0, {'children-display': <'submenu'>}, @av [])".into(),
                    1 => restore.into(),
                    2 => hud.into(),
                    3 => quit.into(),
                    _ => return Err(bad()),
                };
                Ok(format!("(uint32 1,{row})"))
            }
            (Ok(MENU), Ok("Event")) => {
                let id = unsafe { (item.g.g_variant_get_int32)(args.child(0)?.1) };
                let action = match id {
                    1 => Some(Intent::Restore),
                    2 => Some(Intent::ShowHud),
                    3 => Some(Intent::Quit),
                    _ => None,
                };
                if item.ready.get()
                    && args.child(1)?.string()? == "clicked"
                    && let Some(action) = action
                {
                    item.sink.send(PlatformEvent::Action(action));
                }
                Ok("()".into())
            }
            _ => Err(bad()),
        }
    })();
    let response = result.map_or(null_mut(), |s| parse(item.g, &s));
    unsafe {
        if response.is_null() {
            (item.g.g_dbus_method_invocation_return_dbus_error)(
                invocation,
                c"org.freedesktop.DBus.Error.InvalidArgs".as_ptr(),
                c"Unsupported tray request".as_ptr(),
            );
        } else {
            (item.g.g_dbus_method_invocation_return_value)(invocation, response);
            (item.g.g_variant_unref)(response);
        }
    }
}

struct Object<'a> {
    g: &'a Gio,
    conn: Ptr,
    id: u32,
    _item: &'a Item<'a>,
}
impl Drop for Object<'_> {
    fn drop(&mut self) {
        unsafe {
            (self.g.g_dbus_connection_unregister_object)(self.conn, self.id);
        }
    }
}
fn export<'a>(
    bus: &Bus<'a>,
    item: &'a Item<'a>,
    path: &str,
    interface: &str,
    xml: &str,
) -> io::Result<Object<'a>> {
    let g = bus.gio;
    let (xml, path, iface) = (c(xml)?, c(path)?, c(interface)?);
    let info = unsafe { (g.g_dbus_node_info_new_for_xml)(xml.as_ptr(), null_mut()) };
    if info.is_null() {
        return Err(bad());
    }
    let id = unsafe {
        let kind = (g.g_dbus_node_info_lookup_interface)(info, iface.as_ptr());
        let id = (g.g_dbus_connection_register_object)(
            bus.conn,
            path.as_ptr(),
            kind,
            &TABLE,
            (item as *const Item<'_>).cast_mut().cast(),
            null_mut(),
            null_mut(),
        );
        (g.g_dbus_node_info_unref)(info);
        id
    };
    if id == 0 {
        return Err(bad());
    }
    Ok(Object {
        g,
        conn: bus.conn,
        id,
        _item: item,
    })
}

fn registered(bus: &Bus<'_>, owner: &str, ours: &str) -> io::Result<bool> {
    let result = bus.call(
        owner,
        WATCHER_PATH,
        "org.freedesktop.DBus.Properties",
        "GetAll",
        "('org.kde.StatusNotifierWatcher',)",
    )?;
    let props = result.child(0)?;
    let host = props.field(c"IsStatusNotifierHostRegistered")?;
    let items = props.field(c"RegisteredStatusNotifierItems")?;
    if host.kind() != "b" || items.kind() != "as" || items.len() > 4096 {
        return Err(bad());
    }
    let host = unsafe { (bus.gio.g_variant_get_boolean)(host.1) } != 0;
    let values = (0..items.len())
        .map(|i| items.child(i))
        .collect::<io::Result<Vec<_>>>()?;
    Ok(tray_registered(
        host,
        ours,
        values.iter().filter_map(|item| item.string().ok()),
    ))
}

pub(super) fn serve(address: &str, sink: &EventSink, stop: &Stop) -> io::Result<()> {
    let g = Gio::load()?;
    let mut bus = Bus::connect(&g, address, stop)?;
    let item = Item {
        g: &g,
        sink,
        ready: Default::default(),
    };
    let _item = export(&bus, &item, ITEM_PATH, ITEM, ITEM_XML)?;
    let _menu = export(&bus, &item, MENU_PATH, MENU, MENU_XML)?;
    bus.watch(
        DBUS,
        DBUS_PATH,
        DBUS,
        Some("NameOwnerChanged"),
        Some(WATCHER),
    )?;
    let owner = bus
        .call(
            DBUS,
            DBUS_PATH,
            DBUS,
            "GetNameOwner",
            "('org.kde.StatusNotifierWatcher',)",
        )?
        .child(0)?
        .string()?
        .to_owned();
    bus.watch(&owner, WATCHER_PATH, WATCHER, None, None)?;
    bus.watch(
        &owner,
        WATCHER_PATH,
        "org.freedesktop.DBus.Properties",
        Some("PropertiesChanged"),
        None,
    )?;
    let name = unsafe { text((g.g_dbus_connection_get_unique_name)(bus.conn)) }?;
    let ours = format!("{name}{ITEM_PATH}");
    bus.call(
        &owner,
        WATCHER_PATH,
        WATCHER,
        "RegisterStatusNotifierItem",
        "('/StatusNotifierItem',)",
    )?;
    let result = (|| loop {
        let ready = registered(&bus, &owner, &ours)?;
        if item.ready.replace(ready) != ready {
            sink.send(if ready {
                PlatformEvent::TrayAvailable
            } else {
                PlatformEvent::Action(Intent::TrayUnavailable)
            });
        }
        // Revalidate after notifications and periodically in case a watcher did not signal host loss.
        match bus.next(Some(Instant::now() + Duration::from_secs(10))) {
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::TimedOut => (),
            Err(e) => break Err(e),
        }
    })();
    if item.ready.get() && !stop.requested() {
        sink.send(PlatformEvent::Action(Intent::TrayUnavailable));
    }
    result
}
