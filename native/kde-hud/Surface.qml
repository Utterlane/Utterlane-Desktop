// SPDX-License-Identifier: Apache-2.0
import QtQuick
import "view-state.js" as HudState

Item {
    id: surface
    required property var host
    property var model: HudState.emptyView()
    property string sizeMode: ""
    readonly property rect area: host.workArea

    function updateView(snapshot, frame) {
        model = HudState.applyRead(model, snapshot, frame);
        const mode = model.snapshot?.mode ?? "";
        if (mode !== sizeMode) {
            sizeMode = mode;
            const size = host.barSize(mode);
            hud.preferredBarWidth = size.width;
            hud.preferredBarHeight = size.height;
        }
    }

    function clearView() {
        model = HudState.emptyView();
    }

    Item {
        id: bounds
        x: surface.area.x
        y: surface.area.y
        width: surface.area.width
        height: surface.area.height
        HudView {
            id: hud
            workArea: bounds
            snapshot: surface.model.snapshot
            frame: surface.model.frame
            keyboardFocused: surface.host.keyboardFocused
            onCommand: (opcode, epoch, args) => surface.host.command(opcode, epoch, args)
            onViewChanged: (width, hover, hold) => surface.host.reportView(width, hover, hold)
            onGeometryCommitted: (width, height) => surface.host.saveBarSize(surface.sizeMode, width, height)
        }
    }

    // Qt's input mask belongs to the whole layer surface and stays in output-local logical units.
    readonly property rect hudRect: hud.visible
        ? Qt.rect(bounds.x + hud.x, bounds.y + hud.y, hud.width, hud.height) : Qt.rect(0, 0, 0, 0)
    readonly property rect popupRect: hud.menuRect
    readonly property real radius: hud.inputRadius
    function updateMask() {
        if (host)
            host.updateMask(hudRect, radius, popupRect);
    }
    onHudRectChanged: updateMask()
    onPopupRectChanged: updateMask()
    onRadiusChanged: updateMask()
    Component.onCompleted: updateMask()
}
