export interface Attachment {
  id: number;
  name: string;
  path: string;
  kind: "text" | "image";
  sent: boolean;
  unavailable: boolean;
}

export interface AttachmentConflict {
  id: number;
  path: string;
  canForce: boolean;
}

export interface AddAttachmentsResult {
  attachments: Attachment[];
  errors: string[];
}

export class AttachmentShelf {
  readonly root = document.createElement("section");
  private readonly list = document.createElement("ul");
  private key = "";

  constructor(
    private readonly insertReference: (id: number) => void,
    private readonly removeAttachment: (id: number) => void,
  ) {
    this.root.className = "assistant-attachment-shelf";
    this.root.setAttribute("aria-label", "本对话附件");
    const heading = document.createElement("h2");
    heading.textContent = "本对话附件";
    this.list.className = "assistant-attachment-list";
    this.root.append(heading, this.list);
    this.root.hidden = true;
  }

  render(attachments: readonly Attachment[], removing: Set<number>, readInProgress: boolean): void {
    this.root.hidden = attachments.length === 0;
    const key = JSON.stringify([attachments, [...removing]]);
    if (key !== this.key) {
      this.key = key;
      this.list.replaceChildren(...attachments.map(item => this.createItem(item, removing.has(item.id))));
    }
    for (const button of this.list.querySelectorAll<HTMLButtonElement>(".assistant-shelf-remove")) {
      button.disabled = readInProgress || button.dataset.removing === "true";
    }
  }

  private createItem(item: Attachment, removing: boolean): HTMLLIElement {
    const row = document.createElement("li");
    row.className = `assistant-shelf-item assistant-attachment-${item.kind}`;
    row.classList.toggle("is-unavailable", item.unavailable);
    row.title = item.path;

    const insert = document.createElement("button");
    insert.type = "button";
    insert.className = "assistant-shelf-insert";
    const name = document.createElement("span");
    name.textContent = item.name;
    insert.setAttribute("aria-label", item.unavailable ? `${item.name} 不可用` : `引用 ${item.name}`);
    insert.disabled = removing || item.unavailable;
    insert.append(name);
    if (item.unavailable) {
      const status = document.createElement("small");
      status.textContent = "不可用";
      insert.append(status);
    }
    insert.addEventListener("mousedown", event => event.preventDefault());
    insert.addEventListener("click", () => this.insertReference(item.id));

    const remove = document.createElement("button");
    remove.type = "button";
    remove.className = "assistant-shelf-remove";
    remove.dataset.removing = String(removing);
    remove.setAttribute("aria-label", `从对话移除 ${item.name}`);
    remove.textContent = "×";
    remove.addEventListener("click", () => this.removeAttachment(item.id));
    row.append(insert, remove);
    return row;
  }
}
