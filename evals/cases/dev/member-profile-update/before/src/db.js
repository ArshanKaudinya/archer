const members = new Map([
  [1, { id: 1, name: "Ada", bio: "", role: "admin", duesPaidUntil: "2025-12-31" }],
  [2, { id: 2, name: "Lin", bio: "Mostly science fiction", role: "member", duesPaidUntil: "2025-03-31" }],
]);

export const db = {
  members: {
    async findById(id) {
      const member = members.get(id);
      return member ? { ...member } : undefined;
    },
    async save(member) {
      members.set(member.id, { ...member });
    },
  },
};
