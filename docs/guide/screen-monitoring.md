# Screen Monitoring

Screen Monitoring lets you see what each PC is showing, from the Web Admin. It only shows the screen. You cannot type, click or control a PC with it.

It is off until you turn it on. It works only on your shop's network, and only while you have the **Screens** page open.

## Before you turn it on

- **The PCs show nothing.** A customer is not told that you are watching. There is no sign on the PC and OpenPiso gives no notice. Post your own notice in the shop, for example near the Central Terminal, saying that screens may be viewed. Telling your customers is your responsibility.
- **Nothing is kept.** The pictures are never saved, on the Server PC or anywhere else. There is no history to look back on. Watching is not written in the Audit Log. Turning Screen Monitoring on or off is.
- **It is not evidence.** A device on your shop's network can pretend to be one of your PCs and send a fake picture. Use Screen Monitoring to keep an eye on the shop, not to prove what a customer did.

## Turn it on

1. In the Web Admin, open **Settings**, then **Security**.
2. Under **Screen Monitoring**, turn on **Allow the Screens page**.

You should now see **Screens** in the sidebar.

To turn it off, turn off **Allow the Screens page**. Every Screens page that is open, on any phone or computer, stops showing pictures at once.

## Watch your PCs

1. Click **Screens** in the sidebar.
2. Each PC has a tile, in name order. On a phone there are two tiles in each row.
3. A tile shows that PC's Screen Feed: a new picture of its screen, a Screen Frame, about twice a second. A PC shows its picture whether or not a customer is using it.

Only the tiles you can see on the page are sent. When you scroll, the tiles that come into view show **Connecting…** for a moment, then the picture.

### See one PC bigger

1. Click a tile. The PC's screen fills the page, sharper and about ten times a second.
2. To go back, click **Back to grid**, or press **Esc**.

### What the pictures do not show

- **The mouse pointer.** It is never in the picture. You can often tell where it is from what it is pointing at, such as a highlighted button.
- **A second monitor.** Only the PC's main screen is shown.
- **A Windows permission prompt.** While Windows asks "Do you want to allow this app to make changes?", the tile shows **No picture**. The picture comes back once the prompt closes.

Games running fullscreen and protected video, such as some streaming sites, have not been tested yet. They may show as a black picture.

## When a tile has no picture

A tile without a picture says why:

| The tile says           | What it means                                                                                | What to do                                                                                  |
| ----------------------- | -------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------- |
| **Offline**             | The PC is off, or the Client cannot reach the Server PC.                                     | Turn the PC on. If it is on, see [Troubleshooting](/troubleshooting).                       |
| **Client needs update** | The PC is online, but its Client is older than Screen Monitoring.                            | Update the Client on that PC. See [Updating](/updating).                                    |
| **No picture**          | The PC is online and its Client is up to date, but no picture has arrived for a few seconds. | Wait. A Windows permission prompt causes this until it closes. If it stays, restart the PC. |

Right after the page opens, or a tile scrolls into view, a tile shows **Connecting…** for a few seconds. This is normal.

## When watching stops

Pictures stop when you close the Screens page, open another page, or switch to another browser tab. They start again when you come back.

If you do not touch the Web Admin for 30 minutes, it signs you out, even while you watch. Moving the mouse over the page or tapping it counts as touching it. When it signs you out, the pictures stop. Sign in again to keep watching.

If the page says **Screen Feed ended. Reload to watch again.**, reload the page. This happens when you are signed out, when Screen Monitoring is turned off, or when the Central Terminal restarts.

Next: [Diskless setups](/diskless)
