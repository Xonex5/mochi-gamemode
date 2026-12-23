import QtQuick
import qs.island

// The bubble while game mode is on: a gamepad. A click opens the control
// center, where the card is.
Item {
    property var payload: ({})
    // What the pointer resting on it shows beside it.
    readonly property string tooltip: {
        const title = payload?.title ?? "";
        const detail = payload?.detail ?? "";
        return "Game mode" + (title === "" ? "" : ` · ${title}`) + (detail === "" ? "" : ` · ${detail}`);
    }

    implicitWidth: 26
    implicitHeight: 26

    Symbol {
        anchors.centerIn: parent
        name: "sports_esports"
        size: 16
        color: Theme.accent
        filled: true
    }
}
