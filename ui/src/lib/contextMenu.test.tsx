import { afterEach, describe, expect, it } from "vitest";
import { allowsSystemMenu, installAppContextMenu } from "./contextMenu";

/** Right-click `el`; whether the system menu would open (the event not cancelled). */
const rightClick = (el: Element) => el.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));

const mount = (html: string) => {
  document.body.innerHTML = html;
  return (sel: string) => document.querySelector(sel)!;
};

let uninstall: (() => void) | null = null;
afterEach(() => {
  uninstall?.();
  uninstall = null;
  document.body.innerHTML = "";
});

describe("the system context menu", () => {
  it("opens only in text fields that can be typed in", () => {
    const $ = mount(`
      <input id="plain"><input id="text" type="text"><input id="search" type="Search"><input id="pw" type="password"><input id="num" type="number">
      <textarea id="area"></textarea><div contenteditable id="editable"><span id="inner">x</span></div>
      <input id="off" disabled><textarea id="areaOff" disabled></textarea>
      <input id="box" type="checkbox"><input id="file" type="file"><input id="range" type="range"><button id="btn">b</button>
      <div id="panel"><span id="label">x</span></div>`);
    for (const id of ["plain", "text", "search", "pw", "num", "area"]) expect(allowsSystemMenu($(`#${id}`)), id).toBe(true);
    for (const id of ["off", "areaOff", "box", "file", "range", "btn", "panel", "label", "editable", "inner"]) expect(allowsSystemMenu($(`#${id}`)), id).toBe(false);
    expect(allowsSystemMenu(null)).toBe(false);
    expect(allowsSystemMenu(window)).toBe(false);
  });

  it("is blocked everywhere else, while the app's own menus still see the click", () => {
    const $ = mount(`<div id="panel"><button id="btn">b</button></div><input id="field"><textarea id="area"></textarea>`);
    let ownMenu = 0;
    $("#panel").addEventListener("contextmenu", () => ownMenu++);
    uninstall = installAppContextMenu();
    expect(rightClick($("#btn"))).toBe(false);
    expect(rightClick($("#panel"))).toBe(false);
    expect(ownMenu).toBe(2);
    expect(rightClick($("#field"))).toBe(true);
    expect(rightClick($("#area"))).toBe(true);
    // Removed: the web view decides again.
    uninstall();
    uninstall = null;
    expect(rightClick($("#btn"))).toBe(true);
  });
});
