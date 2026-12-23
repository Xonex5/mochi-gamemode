pragma ComponentBehavior: Bound
import QtQuick
import qs.island

// The control center's card: the game running and what game mode turned on
// for it, the switch for the automatic mode, and one mark per setting. A
// click on the gamepad turns game mode on or off by hand.
Item {
    id: root

    property var payload: null
    readonly property bool hidden: payload === null
    readonly property bool active: payload?.active ?? false
    readonly property bool auto: payload?.auto ?? true
    // Fixed, so the row of marks is built once: only their colors follow
    // the payload.
    readonly property var marks: [
        {
            "key": "dnd",
            "icon": "moon",
            "label": "Do not disturb"
        },
        {
            "key": "performance",
            "icon": "bolt",
            "label": "Performance"
        },
        {
            "key": "awake",
            "icon": "coffee",
            "label": "Keep awake"
        },
        {
            "key": "crosshair",
            "icon": "gps_fixed",
            "label": "Crosshair"
        }
    ]

    implicitHeight: content.implicitHeight

    Column {
        id: content

        width: parent.width
        spacing: Theme.spaceMedium

        Item {
            width: parent.width
            height: Theme.rowHeight

            Rectangle {
                id: gamepad

                anchors.left: parent.left
                anchors.verticalCenter: parent.verticalCenter
                width: Theme.rowHeight
                height: Theme.rowHeight
                radius: Theme.radiusField
                color: root.active ? Theme.accent : pad.containsMouse ? Theme.highlight : Theme.raised

                Behavior on color {
                    ColorAnimation {
                        duration: Theme.fast
                    }
                }

                Symbol {
                    anchors.centerIn: parent
                    name: "sports_esports"
                    size: 22
                    color: root.active ? Theme.onAccent : Theme.muted
                    filled: root.active
                }

                MouseArea {
                    id: pad

                    anchors.fill: parent
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onClicked: Daemon.command("gamemode", root.active ? "off" : "on", [])
                }
            }

            Column {
                anchors.left: gamepad.right
                anchors.leftMargin: Theme.spaceMedium
                anchors.right: automatic.left
                anchors.rightMargin: Theme.spaceMedium
                anchors.verticalCenter: parent.verticalCenter
                spacing: 2 // design: the two lines of one label

                Text {
                    width: parent.width
                    text: root.payload?.title ?? ""
                    textFormat: Text.PlainText
                    elide: Text.ElideRight
                    color: Theme.foreground
                    font.pixelSize: Theme.textTitle
                    font.family: Theme.fontFamily
                    font.weight: Theme.weightTitle
                }

                Text {
                    width: parent.width
                    text: root.payload?.detail ?? ""
                    textFormat: Text.PlainText
                    elide: Text.ElideRight
                    color: Theme.muted
                    font.pixelSize: Theme.textBody
                    font.family: Theme.fontFamily
                }
            }

            Row {
                id: automatic

                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                spacing: Theme.spaceSmall

                Text {
                    anchors.verticalCenter: parent.verticalCenter
                    text: "Auto"
                    color: Theme.muted
                    font.pixelSize: Theme.textCaption
                    font.family: Theme.fontFamily
                    font.weight: Theme.weightLabel
                }

                Switch {
                    anchors.verticalCenter: parent.verticalCenter
                    checked: root.auto
                    onToggled: checked => Daemon.command("gamemode", "auto", [checked ? "on" : "off"])
                }
            }
        }

        // One mark per setting, with its name: filled with the accent when
        // game mode turned it on, lit when it's on anyway, dim when it's off.
        Row {
            width: parent.width
            spacing: Theme.spaceSmall

            Repeater {
                model: root.marks

                Rectangle {
                    id: mark

                    required property var modelData
                    readonly property var setting: root.payload?.[modelData.key] ?? null
                    readonly property bool on: setting?.on ?? false
                    readonly property bool ours: on && setting?.status === "on"

                    width: (content.width - 3 * Theme.spaceSmall) / 4
                    height: 96 // design: with the row above, fills the card's two rows
                    radius: Theme.radiusField
                    color: ours ? Theme.accent : Theme.raised

                    Behavior on color {
                        ColorAnimation {
                            duration: Theme.fast
                        }
                    }

                    Column {
                        anchors.centerIn: parent
                        spacing: Theme.spaceSmall
                        opacity: mark.on ? 1 : 0.6

                        Symbol {
                            anchors.horizontalCenter: parent.horizontalCenter
                            name: mark.modelData.icon
                            size: 20
                            color: mark.ours ? Theme.onAccent : mark.on ? Theme.foreground : Theme.muted
                            filled: mark.on
                        }

                        Text {
                            anchors.horizontalCenter: parent.horizontalCenter
                            text: mark.modelData.label
                            color: mark.ours ? Theme.onAccent : mark.on ? Theme.foreground : Theme.muted
                            font.pixelSize: Theme.textCaption
                            font.family: Theme.fontFamily
                            font.weight: Theme.weightLabel
                        }
                    }
                }
            }
        }
    }
}
