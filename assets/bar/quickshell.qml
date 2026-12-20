// Written by tuxsculpt. Change anything you like.
import Quickshell
import Quickshell.Hyprland
import QtQuick

Scope {
    SystemClock {
        id: clock
        precision: SystemClock.Minutes
    }

    Variants {
        model: Quickshell.screens

        PanelWindow {
            required property var modelData
            screen: modelData
            anchors { top: true; left: true; right: true }
            implicitHeight: 32
            color: "{{panel}}"

            // Empty outside Hyprland.
            Row {
                anchors { left: parent.left; leftMargin: 12; verticalCenter: parent.verticalCenter }
                spacing: 12
                Repeater {
                    model: Hyprland.workspaces
                    Text {
                        required property var modelData
                        text: modelData.name
                        color: modelData.focused ? "{{accent}}" : "{{muted}}"
                        font.pixelSize: 14
                    }
                }
            }

            Text {
                anchors.centerIn: parent
                text: Qt.formatDateTime(clock.date, "ddd dd MMM  HH:mm")
                color: "{{text}}"
                font.pixelSize: 14
            }
        }
    }
}
