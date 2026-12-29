# Time log

## Requirements

- R1: A person can log whole minutes against a project; bad input is refused with a message.
  - Check: log "Site", 90; a row reads "Site 1 h 30 min". Logging without a project shows a message.
- R2: The page shows the total logged time.
  - Check: log 90 and 45 minutes; the total reads "Total: 2 h 15 min".
- R3: An entry can be deleted, and the total follows.
  - Check: delete the 45 minute row; only the other row remains and the total reads "Total: 1 h 30 min".
- R4: An empty log says so.
  - Check: a new log reads "No time logged yet." and "Total: 0 h 0 min".

## Not doing

- Saving entries across server restarts.
