# Contact book

## Requirements

- R1: A person can save a contact with a name and a valid, unused email; otherwise a message says why.
  - Check: save "Ada", "ada@example.com"; a row shows both. Saving the same email again shows a message.
- R2: The list is sorted by name and can be searched by name or email.
  - Check: save "Zed" then "Ada"; Ada is listed first. Searching "zed" leaves only Zed.
- R3: A contact can be deleted.
  - Check: delete Ada; only Zed remains.
- R4: An empty list and an empty search each say what happened.
  - Check: a new book reads "No contacts yet."; searching "qq" reads `No contacts match "qq".`

## Not doing

- Editing a contact.
