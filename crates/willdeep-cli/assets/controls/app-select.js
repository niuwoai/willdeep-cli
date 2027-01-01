// Shared by React and the bundled standalone pages. Keep the form field for
// labels, validation and FormData. The visible menu lives in the top layer.
(() => {
  if (typeof document === "undefined") return;
  const root = document.documentElement;
  if (document.currentScript?.hasAttribute("data-wd-selects")) root.dataset.wdSelects = "";
  const selector = root.hasAttribute("data-wd-selects") ? "select" : "select.wd-select";
  const gap = 5;
  const edge = 8;
  let current;
  let serial = 0;

  function control(target) {
    return target instanceof HTMLSelectElement && target.matches(selector)
      && !target.multiple && target.size <= 1 && !target.matches(":disabled");
  }

  function position(field, menu) {
    const box = field.getBoundingClientRect();
    const below = window.innerHeight - box.bottom - edge - gap;
    const above = box.top - edge - gap;
    const upward = below < Math.min(menu.scrollHeight + 2, 280) && above > below;
    const width = Math.min(window.innerWidth - edge * 2, Math.max(box.width, 170));
    menu.style.width = width + "px";
    menu.style.left = Math.max(edge, Math.min(box.left, window.innerWidth - width - edge)) + "px";
    menu.style.maxHeight = Math.min(280, Math.max(0, upward ? above : below)) + "px";
    menu.style.top = (upward ? box.top - gap - menu.offsetHeight : box.bottom + gap) + "px";
  }

  function close() {
    if (!current) return;
    const { field, menu, observer } = current;
    current = undefined;
    observer.disconnect();
    field.removeAttribute("aria-controls");
    field.removeAttribute("aria-activedescendant");
    field.removeAttribute("aria-expanded");
    menu.remove();
  }

  function activate(index, scroll = true) {
    const state = current;
    if (!state || !state.items[index]) return;
    state.items[state.index]?.row.removeAttribute("data-active");
    state.index = index;
    const { row } = state.items[index];
    row.dataset.active = "";
    state.field.setAttribute("aria-activedescendant", row.id);
    if (!scroll) return;
    const { menu } = state;
    if (row.offsetTop < menu.scrollTop) menu.scrollTop = row.offsetTop;
    else if (row.offsetTop + row.offsetHeight > menu.scrollTop + menu.clientHeight) {
      menu.scrollTop = row.offsetTop + row.offsetHeight - menu.clientHeight;
    }
  }

  function choose(item) {
    const { field } = current;
    close();
    if (!control(field) || !field.contains(item.option) || item.option.matches(":disabled")) return;
    if (item.option.selected) return;
    field.selectedIndex = item.option.index;
    field.dispatchEvent(new Event("input", { bubbles: true }));
    field.dispatchEvent(new Event("change", { bubbles: true }));
  }

  function populate(field, menu) {
    const items = [];
    let group;
    for (const option of field.options) {
      const parent = option.parentElement;
      if (option.hidden || parent.hidden) continue;
      if (parent.tagName === "OPTGROUP" && parent !== group) {
        group = parent;
        const heading = document.createElement("span");
        heading.className = "wd-select-group";
        heading.textContent = group.label;
        menu.append(heading);
      }
      const row = document.createElement("span");
      row.className = "wd-select-option";
      row.id = menu.id + "-" + option.index;
      row.setAttribute("role", "option");
      row.setAttribute("aria-selected", String(option.selected));
      row.textContent = option.label;
      menu.append(row);
      if (option.disabled || parent.disabled) {
        row.setAttribute("aria-disabled", "true");
        continue;
      }
      const index = items.push({ option, row }) - 1;
      row.onpointermove = () => activate(index, false);
      row.onclick = event => {
        event.preventDefault();
        if (current?.menu === menu) choose(items[index]);
      };
    }
    return items;
  }

  function fieldLabel(field) {
    if (field.hasAttribute("aria-label")) return field.getAttribute("aria-label");
    const label = field.labels?.[0]?.cloneNode(true);
    label?.querySelectorAll("select").forEach(child => child.remove());
    return label?.textContent?.trim() || field.title;
  }

  function open(field, last = false) {
    close();
    const menu = document.createElement("span");
    menu.id = "wd-select-list-" + ++serial;
    menu.className = "wd-select-menu";
    menu.setAttribute("role", "listbox");
    const label = fieldLabel(field);
    if (label) menu.setAttribute("aria-label", label);
    const items = populate(field, menu);
    if (!items.length) return;
    menu.onmousedown = event => event.preventDefault();
    menu.onclick = event => event.preventDefault();
    if (menu.showPopover) menu.popover = "manual";
    field.focus({ preventScroll: true });
    (field.closest("label") || field).after(menu);
    menu.showPopover?.();
    field.setAttribute("aria-controls", menu.id);
    field.setAttribute("aria-expanded", "true");
    position(field, menu);
    const observer = new MutationObserver(records => {
      if (!field.isConnected || !control(field) || !menu.isConnected ||
        records.some(record => field.contains(record.target))) close();
    });
    observer.observe(root, { subtree: true, childList: true });
    observer.observe(field, {
      subtree: true, attributes: true, characterData: true,
      attributeFilter: ["disabled", "hidden", "value", "label", "selected"],
    });
    current = { field, menu, observer, items, index: -1, prefix: "", time: 0 };
    const selected = items.findIndex(item => item.option.selected);
    activate(selected >= 0 ? selected : last ? items.length - 1 : 0);
  }

  function navigate(event) {
    const { key, target } = event;
    if (!control(target) || event.isComposing || event.metaKey || event.ctrlKey) return;
    if (!current) {
      if (![" ", "Enter", "ArrowDown", "ArrowUp", "F4"].includes(key)) return;
      event.preventDefault();
      event.stopPropagation();
      open(target, key === "ArrowUp");
      return;
    }
    if (key === "Tab") return close();
    const { items, index } = current;
    const last = items.length - 1;
    const moves = { ArrowDown: index + 1, ArrowUp: index - 1, Home: 0, End: last, PageDown: index + 8, PageUp: index - 8 };
    if (Object.hasOwn(moves, key)) activate(Math.max(0, Math.min(moves[key], last)));
    else if (key === "Escape" || key === "F4") close();
    else if (key === "Enter" || key === " ") choose(items[index]);
    else if (key.length === 1) {
      const now = performance.now();
      const prefix = now - current.time < 700 ? current.prefix : "";
      current.prefix = (prefix + key).toLocaleLowerCase();
      current.time = now;
      activate(items.findIndex(item => item.option.label.toLocaleLowerCase().startsWith(current.prefix)));
    } else return;
    event.preventDefault();
    event.stopPropagation();
  }

  document.addEventListener("keydown", navigate, true);
  document.addEventListener("mousedown", event => {
    if (event.button === 0 && control(event.target)) event.preventDefault();
  }, true);
  document.addEventListener("click", event => {
    if (!control(event.target)) return;
    event.preventDefault();
    if (current?.field === event.target) close();
    else open(event.target);
  }, true);
  function dismiss(event) {
    if (current && event.target !== current.field && !current.menu.contains(event.target)) close();
  }
  document.addEventListener("pointerdown", dismiss, true);
  document.addEventListener("focusin", dismiss, true);
  document.addEventListener("scroll", dismiss, true);
  window.addEventListener("resize", close);
  window.addEventListener("blur", close);
})();
