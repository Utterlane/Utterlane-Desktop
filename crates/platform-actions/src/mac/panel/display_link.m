#import <AppKit/AppKit.h>
#import <CoreVideo/CoreVideo.h>
#include <stdbool.h>
#include <stdint.h>
#include <math.h>

// Only this token crosses the display callback boundary. Its source is invalidated on the
// main thread before the Rust callback context can be released.
@interface UtterlaneHudWake : NSObject
@property(nonatomic, readonly) CFRunLoopSourceRef source;
- (instancetype)initWithSource:(CFRunLoopSourceRef)source;
- (void)signal;
@end

@implementation UtterlaneHudWake
- (instancetype)initWithSource:(CFRunLoopSourceRef)source {
    if ((self = [super init])) {
        CFRetain(source);
        _source = source;
    }
    return self;
}
- (void)signal {
    CFRunLoopSourceSignal(_source);
    CFRunLoopWakeUp(CFRunLoopGetMain());
}
- (void)dealloc { if (_source) CFRelease(_source); }
@end

typedef void (*HudCallback)(void *, uint32_t);
enum { DisplayTick, Deadline, ScreenChange, OcclusionChange, ResignKey, ForegroundChange, WindowClose };

@interface UtterlaneHudDriver : NSObject
@property(nonatomic, weak) NSPanel *panel;
@property(nonatomic) HudCallback callback;
@property(nonatomic) void *context;
@property(nonatomic) CVDisplayLinkRef link;
@property(nonatomic, strong) UtterlaneHudWake *wake;
@property(nonatomic, strong) NSTimer *timer;
@property(nonatomic, strong) NSMutableArray *observers;
@property(nonatomic, strong) NSRunningApplication *previousApp;
@property(nonatomic, weak) NSWindow *previousWindow;
@property(nonatomic, weak) NSResponder *previousResponder;
@property(nonatomic) uint32_t deferred;
- (void)emit:(uint32_t)event;
@end

@implementation UtterlaneHudDriver
- (void)emit:(uint32_t)event { if (_callback) _callback(_context, event); }
@end

static void display_wake(void *context) {
    UtterlaneHudDriver *driver = (__bridge UtterlaneHudDriver *)context;
    [driver emit:DisplayTick];
}

uint32_t utterlane_hud_screen(NSScreen *screen) {
    return [screen.deviceDescription[@"NSScreenNumber"] unsignedIntValue];
}

NSPoint utterlane_hud_event_point(NSEvent *event) {
    // Quartz's point is part of the individual queued event. A later live mouseLocation
    // would let an out-and-back drag turn into a short click when events drain together.
    CGEventRef recorded = event.CGEvent;
    NSScreen *primary = NSScreen.screens.firstObject;
    if (recorded && primary) {
        CGPoint p = CGEventGetLocation(recorded);
        return NSMakePoint(p.x, NSMaxY(primary.frame) - p.y);
    }
    return event.window ? [event.window convertPointToScreen:event.locationInWindow] : NSEvent.mouseLocation;
}

void utterlane_hud_defer(void *handle, uint32_t event) {
    UtterlaneHudDriver *driver = (__bridge UtterlaneHudDriver *)handle;
    uint32_t queued = driver.deferred;
    driver.deferred = queued | (1u << event);
    if (queued) return;
    __weak UtterlaneHudDriver *weakDriver = driver;
    CFRunLoopPerformBlock(CFRunLoopGetMain(), kCFRunLoopCommonModes, ^{
        UtterlaneHudDriver *owner = weakDriver;
        uint32_t pending = owner.deferred;
        owner.deferred = 0;
        for (uint32_t index = Deadline; index <= WindowClose; index++) {
            if (pending & (1u << index)) [owner emit:index];
        }
    });
    CFRunLoopWakeUp(CFRunLoopGetMain());
}

bool utterlane_hud_on_screen(NSPanel *panel) {
    return (panel.occlusionState & NSWindowOcclusionStateVisible) != 0;
}

void *utterlane_hud_driver_new(NSPanel *panel, HudCallback callback, void *context) {
    UtterlaneHudDriver *driver = [UtterlaneHudDriver new];
    driver.panel = panel;
    driver.callback = callback;
    driver.context = context;
    driver.observers = [NSMutableArray array];
    __weak UtterlaneHudDriver *weakDriver = driver;
    void (^observe)(NSNotificationCenter *, NSString *, id, uint32_t) =
        ^(NSNotificationCenter *center, NSString *name, id object, uint32_t event) {
            id token = [center addObserverForName:name object:object queue:NSOperationQueue.mainQueue
                usingBlock:^(NSNotification *note) { [weakDriver emit:event]; }];
            [driver.observers addObject:@[center, token]];
        };
    NSNotificationCenter *center = NSNotificationCenter.defaultCenter;
    observe(center, NSWindowDidChangeScreenNotification, panel, ScreenChange);
    observe(center, NSWindowDidChangeBackingPropertiesNotification, panel, ScreenChange);
    observe(center, NSApplicationDidChangeScreenParametersNotification, nil, ScreenChange);
    observe(center, NSWindowDidChangeOcclusionStateNotification, panel, OcclusionChange);
    observe(center, NSWindowDidResignKeyNotification, panel, ResignKey);
    observe(center, NSWindowWillCloseNotification, panel, WindowClose);
    observe(NSWorkspace.sharedWorkspace.notificationCenter,
            NSWorkspaceDidActivateApplicationNotification, nil, ForegroundChange);
    return (__bridge_retained void *)driver;
}

void utterlane_hud_driver_stop_link(void *handle) {
    UtterlaneHudDriver *driver = (__bridge UtterlaneHudDriver *)handle;
    if (driver.wake) CFRunLoopSourceInvalidate(driver.wake.source);
    if (driver.link) {
        CVDisplayLinkStop(driver.link);
        CVDisplayLinkRelease(driver.link);
        driver.link = NULL;
    }
    driver.wake = nil;
}

bool utterlane_hud_driver_start_link(void *handle, uint32_t display) {
    UtterlaneHudDriver *driver = (__bridge UtterlaneHudDriver *)handle;
    CVDisplayLinkRef link = NULL;
    if (!display || CVDisplayLinkCreateWithCGDisplay(display, &link) != kCVReturnSuccess || !link) {
        if (link) CVDisplayLinkRelease(link);
        return false;
    }
    driver.link = link;
    CFRunLoopSourceContext context = { .info = (__bridge void *)driver, .perform = display_wake };
    CFRunLoopSourceRef source = CFRunLoopSourceCreate(NULL, 0, &context);
    if (!source) {
        utterlane_hud_driver_stop_link(handle);
        return false;
    }
    UtterlaneHudWake *wake = [[UtterlaneHudWake alloc] initWithSource:source];
    driver.wake = wake;
    CFRunLoopAddSource(CFRunLoopGetMain(), source, kCFRunLoopCommonModes);
    CFRelease(source);
    CVReturn status = CVDisplayLinkSetOutputHandler(link,
        ^CVReturn(CVDisplayLinkRef link, const CVTimeStamp *now, const CVTimeStamp *output,
                  CVOptionFlags inFlags, CVOptionFlags *outFlags) {
            [wake signal];
            return kCVReturnSuccess;
        });
    if (status != kCVReturnSuccess || CVDisplayLinkStart(link) != kCVReturnSuccess) {
        utterlane_hud_driver_stop_link(handle);
        return false;
    }
    return true;
}

void utterlane_hud_driver_deadline(void *handle, double seconds) {
    UtterlaneHudDriver *driver = (__bridge UtterlaneHudDriver *)handle;
    [driver.timer invalidate];
    driver.timer = nil;
    if (seconds < 0.) return;
    __weak UtterlaneHudDriver *weakDriver = driver;
    driver.timer = [NSTimer timerWithTimeInterval:seconds repeats:NO block:^(NSTimer *timer) {
        UtterlaneHudDriver *owner = weakDriver;
        if (owner.timer != timer) return;
        owner.timer = nil;
        [owner emit:Deadline];
    }];
    [NSRunLoop.mainRunLoop addTimer:driver.timer forMode:NSRunLoopCommonModes];
}

void utterlane_hud_driver_drop(void *handle) {
    UtterlaneHudDriver *driver = (__bridge_transfer UtterlaneHudDriver *)handle;
    driver.callback = NULL;
    utterlane_hud_driver_deadline(handle, -1.);
    utterlane_hud_driver_stop_link(handle);
    for (NSArray *pair in driver.observers) [pair[0] removeObserver:pair[1]];
}

void utterlane_hud_remember_focus(void *handle) {
    UtterlaneHudDriver *driver = (__bridge UtterlaneHudDriver *)handle;
    driver.previousApp = NSWorkspace.sharedWorkspace.frontmostApplication;
    NSWindow *window = NSApp.keyWindow;
    if (driver.previousApp.processIdentifier == NSProcessInfo.processInfo.processIdentifier
        && window != driver.panel) {
        driver.previousWindow = window;
        driver.previousResponder = window.firstResponder;
    }
}

bool utterlane_hud_same_foreground(void *handle) {
    UtterlaneHudDriver *driver = (__bridge UtterlaneHudDriver *)handle;
    NSRunningApplication *front = NSWorkspace.sharedWorkspace.frontmostApplication;
    if (!front || !driver.previousApp || driver.previousApp.terminated || ![front isEqual:driver.previousApp]) return false;
    if (front.processIdentifier != NSProcessInfo.processInfo.processIdentifier) return true;
    NSWindow *key = NSApp.keyWindow;
    return !key || key == driver.panel || key == driver.previousWindow;
}

void utterlane_hud_release_focus(void *handle, bool restore, bool reshow, bool ordered) {
    UtterlaneHudDriver *driver = (__bridge UtterlaneHudDriver *)handle;
    NSPanel *panel = driver.panel;
    restore = restore && panel.keyWindow && utterlane_hud_same_foreground(handle);
    NSWindow *previous = driver.previousWindow;
    NSResponder *responder = driver.previousResponder;
    if (ordered) [panel orderOut:nil];
    if (restore && utterlane_hud_same_foreground(handle) && NSApp.active && previous.visible) {
        NSWindow *key = NSApp.keyWindow;
        if (!key || key == previous) {
            if (!key) [previous makeKeyWindow];
            if (previous.keyWindow && (responder == previous
                || ([responder isKindOfClass:NSView.class] && ((NSView *)responder).window == previous))) {
                [previous makeFirstResponder:responder];
            }
        }
    }
    driver.previousApp = nil;
    driver.previousWindow = nil;
    driver.previousResponder = nil;
    if (ordered && reshow) [panel orderFrontRegardless];
}

void utterlane_hud_track(NSView *view) {
    NSTrackingArea *tracking = [[NSTrackingArea alloc] initWithRect:NSZeroRect
        options:NSTrackingMouseEnteredAndExited | NSTrackingActiveAlways | NSTrackingInVisibleRect
        owner:view userInfo:nil];
    [view addTrackingArea:tracking];
}

void utterlane_hud_track_control(NSView *view, NSObject *owner) {
    NSTrackingArea *tracking = [[NSTrackingArea alloc] initWithRect:NSZeroRect
        options:NSTrackingMouseEnteredAndExited | NSTrackingActiveAlways | NSTrackingInVisibleRect
        owner:owner userInfo:nil];
    [view addTrackingArea:tracking];
}

void utterlane_hud_appearance(NSView *view, bool dark) {
    view.appearance = [NSAppearance appearanceNamed:dark ? NSAppearanceNameDarkAqua : NSAppearanceNameAqua];
}

void utterlane_hud_capture_tint(NSButton *button, bool active, bool dark) {
    NSColor *color = active
        ? (dark ? [NSColor colorWithSRGBRed:0.95 green:0.72 blue:0.71 alpha:1.]
                : [NSColor colorWithSRGBRed:0.70 green:0.15 blue:0.12 alpha:1.])
        : (dark ? [NSColor colorWithSRGBRed:244.0 / 255.0 green:204.0 / 255.0 blue:117.0 / 255.0 alpha:1.]
                : [NSColor colorWithSRGBRed:169.0 / 255.0 green:117.0 / 255.0 blue:11.0 / 255.0 alpha:1.]);
    button.attributedTitle = [[NSAttributedString alloc] initWithString:button.title
        attributes:@{NSForegroundColorAttributeName: color}];
}

void utterlane_hud_cancel_tint(NSButton *button, bool armed, bool dark) {
    NSColor *color = armed
        ? (dark ? [NSColor colorWithSRGBRed:0.95 green:0.72 blue:0.71 alpha:1.]
                : [NSColor colorWithSRGBRed:0.70 green:0.15 blue:0.12 alpha:1.])
        : NSColor.labelColor;
    if (@available(macOS 10.14, *)) button.contentTintColor = color;
    button.attributedTitle = [[NSAttributedString alloc] initWithString:button.title
        attributes:@{NSForegroundColorAttributeName: color}];
}

void utterlane_hud_cancel_icon(NSButton *button) {
    NSImage *image = [NSImage imageWithSize:NSMakeSize(16, 16) flipped:NO drawingHandler:^BOOL(NSRect rect) {
        [NSGraphicsContext saveGraphicsState];
        NSAffineTransform *transform = [NSAffineTransform transform];
        [transform scaleBy:16. / 24.];
        [transform concat];
        NSBezierPath *path = [NSBezierPath bezierPath];
        [path moveToPoint:NSMakePoint(4, 17)];
        [path lineToPoint:NSMakePoint(20, 17)];
        [path moveToPoint:NSMakePoint(9, 17)];
        [path lineToPoint:NSMakePoint(9, 20)];
        [path lineToPoint:NSMakePoint(15, 20)];
        [path lineToPoint:NSMakePoint(15, 17)];
        [path moveToPoint:NSMakePoint(6, 17)];
        [path lineToPoint:NSMakePoint(7, 4)];
        [path lineToPoint:NSMakePoint(17, 4)];
        [path lineToPoint:NSMakePoint(18, 17)];
        [path moveToPoint:NSMakePoint(10, 13)];
        [path lineToPoint:NSMakePoint(10, 7)];
        [path moveToPoint:NSMakePoint(14, 13)];
        [path lineToPoint:NSMakePoint(14, 7)];
        path.lineWidth = 1.65;
        path.lineCapStyle = NSLineCapStyleRound;
        path.lineJoinStyle = NSLineJoinStyleRound;
        [NSColor.blackColor setStroke];
        [path stroke];
        [NSGraphicsContext restoreGraphicsState];
        return YES;
    }];
    image.template = YES;
    button.title = @"";
    button.image = image;
    button.imagePosition = NSImageOnly;
    button.imageScaling = NSImageScaleNone;
}

void utterlane_hud_keyboard_icon(NSButton *button) {
    // Draw the approved 24-unit, 1.65-stroke keyboard glyph at the same 16-point optical size as
    // the other HUD icons. A template image lets AppKit tint it for the active appearance.
    NSImage *image = [NSImage imageWithSize:NSMakeSize(16, 16) flipped:NO drawingHandler:^BOOL(NSRect rect) {
        [NSGraphicsContext saveGraphicsState];
        NSAffineTransform *transform = [NSAffineTransform transform];
        [transform scaleBy:16. / 24.];
        [transform concat];
        NSBezierPath *path = [NSBezierPath bezierPath];
        // The SVG's top-left coordinates become AppKit's bottom-left canvas: the keycap occupies
        // y 5..18, the key row y 14 and the space bar y 10.
        [path appendBezierPathWithRoundedRect:NSMakeRect(2, 5, 20, 13) xRadius:2 yRadius:2];
        const CGFloat keys[] = {5, 9, 13, 17, 21};
        for (NSUInteger index = 0; index < sizeof(keys) / sizeof(keys[0]); ++index) {
            [path moveToPoint:NSMakePoint(keys[index], 14)];
            [path lineToPoint:NSMakePoint(keys[index] + 1, 14)];
        }
        [path moveToPoint:NSMakePoint(6, 10)];
        [path lineToPoint:NSMakePoint(7, 10)];
        [path moveToPoint:NSMakePoint(10, 10)];
        [path lineToPoint:NSMakePoint(17, 10)];
        path.lineWidth = 1.65;
        path.lineCapStyle = NSLineCapStyleRound;
        path.lineJoinStyle = NSLineJoinStyleRound;
        [NSColor.blackColor setStroke];
        [path stroke];
        [NSGraphicsContext restoreGraphicsState];
        return YES;
    }];
    image.template = YES;
    button.title = @"";
    button.image = image;
    button.imagePosition = NSImageOnly;
    button.imageScaling = NSImageScaleNone;
}

void utterlane_hud_accessibility(NSView *view, NSString *label, NSString *identifier, bool enabled) {
    view.accessibilityElement = enabled;
    view.accessibilityLabel = label;
    view.accessibilityIdentifier = identifier;
    if ([view isKindOfClass:NSButton.class]) view.accessibilityHelp = view.toolTip;
}

void utterlane_hud_announce(NSView *view, NSString *stage) {
    NSAccessibilityPostNotificationWithUserInfo(view, NSAccessibilityAnnouncementRequestedNotification,
        @{NSAccessibilityAnnouncementKey: stage, NSAccessibilityPriorityKey: @(NSAccessibilityPriorityMedium)});
}

void utterlane_hud_progress_ax(NSView *view, double fraction) {
    view.accessibilityElement = fraction >= 0.;
    view.accessibilityRole = NSAccessibilityProgressIndicatorRole;
    view.accessibilityLabel = @"Transcribing";
    view.accessibilityValue = fraction >= 0. ? @(fraction) : nil;
    view.accessibilityMinValue = @0;
    view.accessibilityMaxValue = @1;
}

void utterlane_hud_caption(NSTextField *field, NSString *caption) {
    // Measure the actual native font at the current width. Search a bounded, Unicode-safe
    // suffix so narrow layouts retain the most recent wrapped words rather than their prefix.
    CGFloat width = field.bounds.size.width - 4.;
    CGFloat height = field.bounds.size.height;
    if (width <= 0. || height <= 0.) return;
    NSDictionary *attributes = @{NSFontAttributeName: field.font ?: [NSFont systemFontOfSize:11.]};
    NSUInteger lo = 0, hi = caption.length;
    while (lo < hi) {
        NSUInteger mid = lo + (hi - lo) / 2;
        NSUInteger start = [caption rangeOfComposedCharacterSequenceAtIndex:mid].location;
        CGFloat measured = [[caption substringFromIndex:start] boundingRectWithSize:NSMakeSize(width, CGFLOAT_MAX)
            options:NSStringDrawingUsesLineFragmentOrigin | NSStringDrawingUsesFontLeading
            attributes:attributes].size.height;
        if (ceil(measured) <= height) hi = mid;
        else lo = mid + 1;
    }
    if (lo < caption.length) lo = [caption rangeOfComposedCharacterSequenceAtIndex:lo].location;
    field.stringValue = [caption substringFromIndex:lo];
}

static NSCursor *diagonal_cursor(bool rising) {
    static NSCursor *up;
    static NSCursor *down;
    NSCursor *cached = rising ? up : down;
    if (cached) return cached;
    NSImage *image = [NSImage imageWithSize:NSMakeSize(18, 18) flipped:NO drawingHandler:^BOOL(NSRect rect) {
        NSBezierPath *path = [NSBezierPath bezierPath];
        CGFloat a = rising ? 4 : 14, b = rising ? 14 : 4;
        [path moveToPoint:NSMakePoint(4, a)]; [path lineToPoint:NSMakePoint(14, b)];
        [path moveToPoint:NSMakePoint(9, a)]; [path lineToPoint:NSMakePoint(4, a)];
        [path lineToPoint:NSMakePoint(4, a + (rising ? 5 : -5))];
        [path moveToPoint:NSMakePoint(9, b)]; [path lineToPoint:NSMakePoint(14, b)];
        [path lineToPoint:NSMakePoint(14, b + (rising ? -5 : 5))];
        [NSColor.whiteColor setStroke]; path.lineWidth = 3.5; [path stroke];
        [NSColor.blackColor setStroke]; path.lineWidth = 1.5; [path stroke];
        return YES;
    }];
    cached = [[NSCursor alloc] initWithImage:image hotSpot:NSMakePoint(9, 9)];
    if (rising) up = cached; else down = cached;
    return cached;
}

void utterlane_hud_cursor(NSView *view, NSRect area, uint32_t edge) {
    NSCursor *cursor = nil;
#if __MAC_OS_X_VERSION_MAX_ALLOWED >= 150000
    if (@available(macOS 15.0, *)) {
        const NSCursorFrameResizePosition positions[] = {
            NSCursorFrameResizePositionTopLeft, NSCursorFrameResizePositionTop,
            NSCursorFrameResizePositionTopRight, NSCursorFrameResizePositionRight,
            NSCursorFrameResizePositionBottomRight, NSCursorFrameResizePositionBottom,
            NSCursorFrameResizePositionBottomLeft, NSCursorFrameResizePositionLeft
        };
        cursor = [NSCursor frameResizeCursorFromPosition:positions[edge] inDirections:NSCursorFrameResizeDirectionsAll];
    }
#endif
    if (!cursor) {
        if (edge == 1 || edge == 5) cursor = NSCursor.resizeUpDownCursor;
        else if (edge == 3 || edge == 7) cursor = NSCursor.resizeLeftRightCursor;
        else cursor = diagonal_cursor(edge == 2 || edge == 6);
    }
    [view addCursorRect:area cursor:cursor];
}
