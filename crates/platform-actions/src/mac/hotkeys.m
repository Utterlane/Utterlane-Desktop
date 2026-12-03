#import <Carbon/Carbon.h>
#import <Foundation/Foundation.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>

enum { Signature = 'UtLn' };
typedef void (*UtterlaneShortcut)(void *, uint32_t);

typedef struct {
    EventHandlerRef handler;
    UtterlaneShortcut dispatch;
    void *context;
    uint32_t binding_count;
    uint32_t down[];
} UtterlaneHotkeys;

static int layout_observer;

static void layout_changed(CFNotificationCenterRef center, void *observer, CFStringRef name,
                           const void *object, CFDictionaryRef info) {
    (void)center; (void)observer; (void)name; (void)object; (void)info;
    [[NSNotificationCenter defaultCenter] postNotificationName:@"UtterlaneKeyboardLayoutChanged" object:nil];
}

void utterlane_mac_watch_layout(bool watch) {
    CFNotificationCenterRef center = CFNotificationCenterGetDistributedCenter();
    if (watch) {
        CFNotificationCenterAddObserver(center, &layout_observer, layout_changed,
            kTISNotifySelectedKeyboardInputSourceChanged, NULL, CFNotificationSuspensionBehaviorCoalesce);
    } else {
        CFNotificationCenterRemoveObserver(center, &layout_observer,
            kTISNotifySelectedKeyboardInputSourceChanged, NULL);
    }
}

// Translate logical binding letters using the active input layout, rather than assuming a US keyboard's physical positions.
static int letter_or_digit(UInt16 symbol, UInt8 modifiers) {
    TISInputSourceRef source = TISCopyCurrentKeyboardLayoutInputSource();
    if (!source) return -1;
    CFDataRef layout = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData);
    int result = -1;
    if (layout && CFDataGetLength(layout) > 0) {
        const UCKeyboardLayout *keyboard = (const UCKeyboardLayout *)CFDataGetBytePtr(layout);
        for (UInt16 key = 0; key < 128; ++key) {
            UInt32 dead = 0;
            UniChar text[4];
            UniCharCount length = 0;
            if (UCKeyTranslate(keyboard, key, kUCKeyActionDown, modifiers, LMGetKbdType(),
                    kUCKeyTranslateNoDeadKeysMask, &dead, 4, &length, text) == noErr
                && length == 1 && (text[0] == symbol || (symbol >= 'A' && symbol <= 'Z' && text[0] == symbol + ('a' - 'A')))) {
                result = key;
                break;
            }
        }
    }
    CFRelease(source);
    return result;
}

static UInt32 native_modifiers(uint32_t flags) {
    return ((flags & 1) ? optionKey : 0) | ((flags & 2) ? controlKey : 0)
        | ((flags & 4) ? shiftKey : 0) | ((flags & 8) ? cmdKey : 0);
}

int utterlane_mac_hotkey_code(UInt16 key, uint32_t flags) {
    UInt32 modifiers = native_modifiers(flags);
    switch (key) {
        case 0x08: return kVK_Delete;
        case 0x20: return kVK_Space;
        case 0x21: return kVK_PageUp;
        case 0x22: return kVK_PageDown;
        case 0x23: return kVK_End;
        case 0x24: return kVK_Home;
        case 0x25: return kVK_LeftArrow;
        case 0x26: return kVK_UpArrow;
        case 0x27: return kVK_RightArrow;
        case 0x28: return kVK_DownArrow;
        case 0x2e: return kVK_ForwardDelete;
    }
    static const UInt16 functions[] = {
        kVK_F1, kVK_F2, kVK_F3, kVK_F4, kVK_F5, kVK_F6, kVK_F7, kVK_F8, kVK_F9, kVK_F10,
        kVK_F11, kVK_F12, kVK_F13, kVK_F14, kVK_F15, kVK_F16, kVK_F17, kVK_F18, kVK_F19, kVK_F20,
    };
    if (key >= 0x70 && key < 0x70 + sizeof(functions) / sizeof(*functions)) return functions[key - 0x70];
    if ((key >= 'A' && key <= 'Z') || (key >= '0' && key <= '9')) {
        // Resolve Command-specific layouts too (e.g. Dvorak–QWERTY Command).
        int found = letter_or_digit(key, (modifiers & cmdKey) >> 8);
        if (found < 0) found = letter_or_digit(key, shiftKey >> 8);
        return found;
    }
    return -1;
}

static OSStatus handle_hotkey(EventHandlerCallRef next, EventRef event, void *context) {
    (void)next;
    UtterlaneHotkeys *hotkeys = context;
    EventHotKeyID id;
    if (GetEventParameter(event, kEventParamDirectObject, typeEventHotKeyID, NULL, sizeof(id), NULL, &id) != noErr
        || id.signature != Signature || id.id == 0) {
        return eventNotHandledErr;
    }
    uint32_t *down = &hotkeys->down[id.id % hotkeys->binding_count];
    bool pressed = GetEventKind(event) == kEventHotKeyPressed;
    if (pressed && *down != id.id) {
        *down = id.id;
        if (hotkeys->dispatch) hotkeys->dispatch(hotkeys->context, id.id);
    } else if (!pressed && *down == id.id) {
        *down = 0;
    }
    return noErr;
}

void *utterlane_mac_hotkeys_install(UtterlaneShortcut dispatch, void *context, uint32_t binding_count) {
    if (!binding_count) return NULL;
    UtterlaneHotkeys *hotkeys = calloc(1, sizeof(*hotkeys) + (size_t)binding_count * sizeof(*hotkeys->down));
    if (!hotkeys) return NULL;
    hotkeys->dispatch = dispatch;
    hotkeys->context = context;
    hotkeys->binding_count = binding_count;
    const EventTypeSpec events[] = {
        { kEventClassKeyboard, kEventHotKeyPressed },
        { kEventClassKeyboard, kEventHotKeyReleased },
    };
    if (InstallEventHandler(GetApplicationEventTarget(), handle_hotkey, 2, events, hotkeys, &hotkeys->handler) != noErr) {
        free(hotkeys);
        return NULL;
    }
    return hotkeys;
}

void utterlane_mac_hotkeys_remove(void *context) {
    UtterlaneHotkeys *hotkeys = context;
    if (RemoveEventHandler(hotkeys->handler) == noErr) {
        free(hotkeys);
    } else {
        // If Carbon retained the callback, suppress dispatch before the Rust context goes away.
        hotkeys->dispatch = NULL;
    }
}

int32_t utterlane_mac_hotkey_register(uint32_t slot, UInt32 code, uint32_t flags, void **binding) {
    const EventHotKeyID id = { Signature, slot };
    EventHotKeyRef native = NULL;
    OSStatus status = RegisterEventHotKey(code, native_modifiers(flags), id,
        GetApplicationEventTarget(), kEventHotKeyExclusive, &native);
    *binding = native;
    return status;
}

int32_t utterlane_mac_hotkey_unregister(void *binding) {
    return UnregisterEventHotKey((EventHotKeyRef)binding);
}
