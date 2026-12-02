# Third-Party Notices

sTerm source code is licensed under Apache License 2.0. Third-party components remain subject to their own licenses.

## Runtime dependencies

| Component | Version | License selected or declared |
| --- | ---: | --- |
| Tauri (tauri, @tauri-apps/api) | 2.12.x | Apache-2.0 or MIT |
| Tauri clipboard manager | 2.5.0 | Apache-2.0 or MIT |
| portable-pty | 0.8.1 | MIT |
| serde / serde_json / uuid / base64 | lockfile-pinned | Apache-2.0 or MIT |
| xterm.js and its fit, search, web-links, serialize addons | 5.5.0 / lockfile-pinned | MIT |
| qrcode | 1.5.4 | MIT |
| jsQR | 1.4.0 | Apache-2.0 |
| data-encoding | lockfile-pinned | MIT |
| url | lockfile-pinned | Apache-2.0 or MIT |
| marked | 18.3.0 | MIT |
| DOMPurify | 3.5.0 | Apache-2.0 (selected from Apache-2.0 OR MPL-2.0) |
| axum / tokio / if-addrs | lockfile-pinned | MIT |
| prost / prost-derive | 0.14.x | Apache-2.0 |
| tokio-tungstenite / tungstenite | 0.29.x | MIT |
| reqwest / sha2 | lockfile-pinned | Apache-2.0 or MIT |
| russh | 0.65.x | Apache-2.0 |
| zip | lockfile-pinned | MIT |

Feishu long connections reuse tokio-tungstenite with TLS and use prost for the Protobuf frames described by the [Feishu Go SDK](https://github.com/larksuite/oapi-sdk-go/tree/v3_main/ws). Both build into the existing executable and require no separate runtime.

The complete resolved dependency graph is recorded in src-tauri/Cargo.lock and package-lock.json. Those lockfiles are the version authority for a release.

Cloudflared (Apache-2.0) and the ngrok agent (subject to ngrok's distribution and service terms) are not bundled. They are downloaded from their official distributions only when the user selects the corresponding public connection. Use of the optional services remains subject to their providers' terms.

## MIT-licensed JavaScript terminal components

The distributed web assets include xterm.js and its addons. They are licensed under the MIT License and include these copyright notices:

    Copyright (c) 2017-2019, The xterm.js authors (https://github.com/xtermjs/xterm.js)
    Copyright (c) 2014-2016, SourceLair Private Company (https://www.sourcelair.com)
    Copyright (c) 2012-2013, Christopher Jeffrey (https://github.com/chjj/)

The QR-code generator qrcode includes this MIT copyright notice:

    Copyright (c) 2012 Ryan Day

## Agent page rendering

The distributed Agent page uses marked (MIT) and DOMPurify (Apache-2.0 selected):

    Copyright (c) 2018+, MarkedJS (https://github.com/markedjs/)
    Copyright (c) 2011-2018, Christopher Jeffrey (https://github.com/chjj/)
    Copyright (c) 2015+, Cure53 and other contributors

DOMPurify is used without source modifications. The Apache-2.0 license is reproduced in the root LICENSE; MIT terms are reproduced below.

## Windows console runtime

The release package redistributes these x64 runtime files:

- conpty.dll
- OpenConsole.exe

They were obtained from the node-pty 1.1.0-beta43 runtime distribution bundled with Microsoft VS Code. The supplied license is MIT; its complete text is included in every release as conpty-LICENSE.txt. Version and checksum details are in [src-tauri/resources/conpty/README.md](src-tauri/resources/conpty/README.md).

## License texts

The following is the MIT License text applicable where a component selects or declares MIT:

    MIT License

    Permission is hereby granted, free of charge, to any person obtaining a copy
    of this software and associated documentation files (the "Software"), to deal
    in the Software without restriction, including without limitation the rights
    to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
    copies of the Software, and to permit persons to whom the Software is
    furnished to do so, subject to the following conditions:

    The above copyright notice and this permission notice shall be included in all
    copies or substantial portions of the Software.

    THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
    IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
    FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
    AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
    LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
    OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
    SOFTWARE.

Apache-2.0 terms are included in the root [LICENSE](LICENSE). This notice is an attribution summary, not legal advice; review new dependencies and their license obligations before release.
