# Goose

Goose is an open source agent that reads and changes files and runs commands
to get a task done. This plugin runs it on this machine, wired to the models
this POM node serves, and lets you talk to it from the Chat.

## Using it

1. Open the **Chat** and pick **Goose** in the selector beside the model.
2. The first time, the plugin downloads Goose (about 60 MB) and starts it;
   the Chat says "Starting Goose..." until it is ready.
3. Ask for a task. Each tool Goose runs shows as a card; before anything
   risky it asks, and you choose Allow or Reject.

Goose works in the machine's projects folder (**Settings > Storage**), the
same one the other agent plugins use. Earlier sessions appear in the Chat's
header and can be reopened.

## Closing it

The plugin has no menu entry. It runs only while used: close it in
**Settings > Background services** to free its memory. Picking Goose in the
Chat opens it again.

## Who can use it

Only the machine's operator. People who sign in through a provider plugin,
and visitors of a demonstration node, never reach it: Goose runs commands on
this machine.
